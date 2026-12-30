//! Scheduled report delivery re-checks each recipient's dataset view gate
//! before sending. A booking-enabled recipient receives the financial CSV;
//! a recipient whose grant was removed after the schedule was saved is not
//! mailed and is counted as `permission_denied` in the ledger.

use chrono::{Duration, Utc};
use core_domain::entities::{NotificationKind, NotificationPreference};
use core_mail::{OutboundEmail, SendReceipt, TransportError, TransportKind};
use core_reports::{MeasureSpec, ReportSpec, VizHint};
use sqlx::PgPool;
use std::sync::Mutex;
use uuid::Uuid;
use worker::config::DeliveryLoopConfig;
use worker::delivery::deliver_due;

fn cfg() -> DeliveryLoopConfig {
    DeliveryLoopConfig {
        from_address: "reports@marula.test".into(),
        from_name: Some("Marula Reports".into()),
        claim_batch: 50,
        poll_secs: 60,
        pool_max: 5,
        statement_cache_capacity: 0,
    }
}

#[derive(Default)]
struct RecordingTransport {
    sent: Mutex<Vec<OutboundEmail>>,
}

#[async_trait::async_trait]
impl core_mail::MailTransport for RecordingTransport {
    fn name(&self) -> &'static str {
        "recording"
    }
    async fn send(&self, message: &OutboundEmail) -> Result<SendReceipt, TransportError> {
        self.sent.lock().expect("mutex").push(message.clone());
        Ok(SendReceipt {
            provider_message_id: Some(format!("rec-{}", message.rfc_message_id)),
        })
    }
}

async fn admin_pool() -> PgPool {
    let url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("delivery permissions harness needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect(&url)
        .await
        .expect("admin pool");
    core_db::run_migrations(&pool).await.expect("migrations");
    sqlx::query("DELETE FROM report_schedules")
        .execute(&pool)
        .await
        .expect("clear stale schedules");
    pool
}

fn reporting_pool(admin_url: &str) -> PgPool {
    let target = if admin_url.contains("marula_app:") {
        admin_url.to_string()
    } else {
        let (scheme_rest, rest) = admin_url
            .split_once("://")
            .unwrap_or(("postgres", admin_url));
        match rest.split_once('@') {
            Some((_creds, host)) => format!("{scheme_rest}://marula_app:marula_app@{host}"),
            None => format!("{scheme_rest}://marula_app:marula_app@{rest}"),
        }
    };
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect_lazy(&target)
        .expect("reporting pool")
}

#[tokio::test]
async fn delivery_skips_a_recipient_who_lost_the_financial_gate() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("delivery permissions harness needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let pool = admin_pool().await;
    let reporting = reporting_pool(&admin_url);
    let suffix = Uuid::now_v7().simple().to_string();
    let org = core_db::orgs::insert_org(
        &pool,
        Uuid::now_v7(),
        &format!("Delivery Gate Co {suffix}"),
        &format!("delivery-gate-{suffix}"),
        "DG",
    )
    .await
    .expect("org");

    let mut tx = pool.begin().await.expect("tx");
    let roles = core_db::orgs::seed_default_roles(&mut tx, org.id)
        .await
        .expect("seed roles");
    tx.commit().await.expect("commit");

    let create = |email: String| {
        let pool = pool.clone();
        async move {
            core_db::users::create_user(
                &pool,
                Uuid::now_v7(),
                org.id,
                &email,
                "Recipient",
                "x",
                "UTC",
            )
            .await
            .expect("user")
        }
    };
    let allowed = create(format!("allowed-{suffix}@marula.test")).await;
    let revoked = create(format!("revoked-{suffix}@marula.test")).await;
    for user in [&allowed, &revoked] {
        core_db::users::assign_role(&pool, user.id, roles["bookkeeper"])
            .await
            .expect("bookkeeper role");
        core_db::notifications::upsert_preference(
            &pool,
            &NotificationPreference {
                user_id: user.id,
                kind: NotificationKind::ReportDelivery,
                in_app: true,
                email: true,
                quiet_from: None,
                quiet_until: None,
                timezone: "UTC".into(),
            },
        )
        .await
        .expect("preference");
    }

    let spec = ReportSpec {
        view: core_reports::ViewId::ProfitabilityDaily,
        filters: vec![],
        group_by: vec![],
        measures: vec![MeasureSpec {
            agg: core_reports::Aggregate::Count,
            column: None,
        }],
        viz: VizHint::Table,
    };
    let (kind, body, viz) = spec.to_parts();
    let definition = Uuid::now_v7();
    let mut tx = pool.begin().await.expect("tx");
    core_db::report_defs::insert(
        &mut tx,
        definition,
        org.id,
        allowed.id,
        &core_db::report_defs::DefinitionFields {
            name: format!("Financial total {suffix}"),
            description: None,
            kind: kind.to_string(),
            spec: serde_json::to_value(&body).expect("spec"),
            card: None,
            viz: viz.to_string(),
            scope: "org".into(),
        },
    )
    .await
    .expect("definition");
    tx.commit().await.expect("commit");

    let now = Utc::now();
    let schedule = Uuid::now_v7();
    let mut tx = pool.begin().await.expect("tx");
    core_db::report_schedules::insert(
        &mut tx,
        schedule,
        org.id,
        allowed.id,
        &core_db::report_schedules::ScheduleFields {
            report_definition_id: definition,
            name: format!("Daily financial {suffix}"),
            recipients: vec![allowed.id, revoked.id],
            cadence: "daily".into(),
            time_of_day: chrono::NaiveTime::from_hms_opt(8, 0, 0).expect("time"),
            day_of_week: None,
            day_of_month: None,
            timezone: "UTC".into(),
            window_days: 7,
            enabled: true,
            next_run_at: now - Duration::minutes(5),
        },
    )
    .await
    .expect("schedule");
    tx.commit().await.expect("commit");

    // The recipient loses the financial role after the schedule was saved.
    sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
        .bind(revoked.id)
        .execute(&pool)
        .await
        .expect("revoke role");

    let transport = RecordingTransport::default();
    let kind = TransportKind::Smtp {
        host: "127.0.0.1".into(),
        port: 2525,
        username: None,
        password: None,
        tls: core_mail::SmtpTlsConfig::default(),
    };
    deliver_due(&pool, &reporting, &transport, &kind, &cfg(), now)
        .await
        .expect("delivery cycle");

    {
        let sent = transport.sent.lock().expect("mutex");
        assert_eq!(
            sent.len(),
            1,
            "only the still-permitted recipient is mailed"
        );
        assert!(
            sent[0].to_addresses[0].contains("allowed-"),
            "got {:?}",
            sent[0].to_addresses
        );
        assert!(
            !sent[0].to_addresses[0].contains("revoked-"),
            "revoked recipient must never receive the financial CSV"
        );
    }

    let ledger = core_db::report_schedules::list_deliveries(&pool, org.id, schedule, 10)
        .await
        .expect("ledger");
    assert_eq!(ledger.len(), 1);
    let (_, status, detail) = &ledger[0];
    assert_eq!(status, "delivered");
    assert_eq!(detail["delivered"], 1);
    assert_eq!(detail["permission_denied"], 1);

    sqlx::query("DELETE FROM orgs WHERE id = $1")
        .bind(org.id)
        .execute(&pool)
        .await
        .expect("cleanup");
}
