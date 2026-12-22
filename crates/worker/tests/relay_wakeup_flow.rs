//! Live-database tests for the notification-driven relay (Wave 52 lane P4).
//!
//! Purpose: prove that a COMMITTED outbox insert wakes the relay through the
//! `marula_events` notification, not through the safety poll. The pacing is
//! set to a 30-second poll, so a row published inside a few seconds can only
//! have been woken by the trigger.
//!
//! Non-purpose: the envelope and stream contract (`core-events` unit tests)
//! and the SSE surface (`core-api`'s realtime suite).

use sqlx::PgPool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify};
use uuid::Uuid;
use worker::effects::{EffectOutcome, RecordingEffectApi};
use worker::queue_runner::{run_queue, QueueCounters, QueuePacing};
use worker::webhook_out::ReqwestSink;

/// The two queue tests share the `jobs` table with each other; a worker in
/// one would claim the other's job. Serialize them within this binary.
static QUEUE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Reset+migrate ONCE per process, the same contract as the other worker
/// suites: tests share one database, and a pool is created per call because
/// each `#[tokio::test]` owns its runtime.
async fn test_pool() -> (PgPool, String) {
    static BOOTSTRAP: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let url = BOOTSTRAP
        .get_or_init(|| async {
            let url = std::env::var("MARULA_TEST_DATABASE_URL")
                .or_else(|_| std::env::var("DATABASE_URL"))
                .expect(
                    "set MARULA_TEST_DATABASE_URL (or DATABASE_URL) to a privileged \
                     Postgres for the relay wakeup test",
                );
            let admin = core_db::connect(&url).await.expect("connect");
            sqlx::query(
            "DO $$ BEGIN DROP SCHEMA IF EXISTS ops CASCADE; DROP SCHEMA IF EXISTS public CASCADE; END $$",
        )
                .execute(&admin)
                .await
                .expect("drop schema");
            sqlx::query("CREATE SCHEMA public")
                .execute(&admin)
                .await
                .expect("create schema");
            core_db::run_migrations(&admin).await.expect("migrations");
            url
        })
        .await
        .clone();
    (core_db::connect(&url).await.expect("pool"), url)
}

async fn published_at(pool: &PgPool, org: Uuid, id: Uuid) -> Option<chrono::DateTime<chrono::Utc>> {
    let mut tx = pool.begin().await.expect("begin probe");
    core_db::set_org(&mut tx, org).await.expect("set_org");
    sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
        "SELECT published_at FROM outbox_events WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .expect("read published_at")
    .flatten()
}

/// A row committed after the relay has taken its first empty pass must be
/// published well inside the 30-second safety poll. The gap between the two
/// numbers is the wakeup.
#[tokio::test]
async fn a_committed_outbox_insert_wakes_the_relay() {
    let (pool, database_url) = test_pool().await;
    let org = Uuid::from_u128(0x6D65_7269_6469_616E_u128 << 64 | 0x52_01);

    // `outbox_events.org_id` is a foreign key, so the org has to exist.
    {
        let mut tx = pool.begin().await.expect("begin seed");
        core_db::set_org(&mut tx, org).await.expect("set_org");
        core_db::orgs::insert_org(&mut *tx, org, "Relay Test", "relay-test", "RLY")
            .await
            .expect("insert org");
        tx.commit().await.expect("commit seed");
    }

    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379".to_string());
    let publisher = core_events::Publisher::connect(&redis_url)
        .await
        .expect("connect redis for the relay test");

    let wakeup = Arc::new(tokio::sync::Notify::new());
    let relay = tokio::spawn(core_events::run_relay(
        pool.clone(),
        publisher,
        100,
        core_events::RelayPacing::notified(Duration::from_secs(30), Arc::clone(&wakeup)),
    ));
    let listener = tokio::spawn(core_events::run_wakeup_listener(
        database_url,
        Arc::clone(&wakeup),
    ));

    // Give the listener time to issue LISTEN and the relay time to take its
    // first (empty) pass. A notification fired before LISTEN is active is
    // lost by design — the safety poll covers it — and this test would then
    // be racing the 30-second poll instead of the wakeup.
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    let id = Uuid::now_v7();
    let started = Instant::now();
    {
        let mut tx = pool.begin().await.expect("begin insert");
        core_db::set_org(&mut tx, org).await.expect("set_org");
        core_db::outbox::insert(
            &mut tx,
            id,
            org,
            "ticket.created",
            "ticket",
            None,
            &serde_json::json!({"wakeup_probe": true}),
        )
        .await
        .expect("insert outbox row");
        tx.commit().await.expect("commit outbox row");
    }

    let deadline = Duration::from_secs(5);
    let mut seen = None;
    while started.elapsed() < deadline {
        if let Some(at) = published_at(&pool, org, id).await {
            seen = Some(at);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let elapsed = started.elapsed();

    relay.abort();
    listener.abort();

    assert!(
        seen.is_some(),
        "the relay did not publish within {deadline:?} (elapsed {elapsed:?}); the safety poll \
         is 30s, so the notification did not wake it"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "published? yes, but after {elapsed:?}, which is not a wakeup"
    );
}

/// Seeds an org for a job row (`jobs.org_id` is a foreign key).
async fn seed_queue_org(pool: &PgPool, suffix: &str) -> Uuid {
    let org = Uuid::now_v7();
    let mut tx = pool.begin().await.expect("begin org seed");
    core_db::set_org(&mut tx, org).await.expect("set_org");
    core_db::orgs::insert_org(
        &mut *tx,
        org,
        "Queue Wake Test",
        &format!("queue-wake-{suffix}-{}", org.simple()),
        "QWK",
    )
    .await
    .expect("insert org");
    tx.commit().await.expect("commit org seed");
    org
}

struct SharedEffects(Arc<RecordingEffectApi>);

impl worker::effects::EffectApi for SharedEffects {
    fn post(
        &self,
        path: &'static str,
        body: serde_json::Value,
    ) -> impl std::future::Future<Output = EffectOutcome> + Send {
        let inner = Arc::clone(&self.0);
        async move { inner.post(path, body).await }
    }
}

async fn enqueue_effect_job(pool: &PgPool, org: Uuid) -> Uuid {
    let mut tx = pool.begin().await.expect("begin enqueue");
    core_db::set_org(&mut tx, org).await.expect("set_org");
    let job = core_db::queue::NewJob {
        org_id: org,
        kind: "automation.effects".into(),
        payload: serde_json::json!({"wakeup_probe": true}),
        max_attempts: 3,
    };
    let id = core_db::queue::enqueue(&mut *tx, &job)
        .await
        .expect("enqueue job");
    tx.commit().await.expect("commit enqueue");
    id
}

async fn wait_for_effect_call(
    effects: &RecordingEffectApi,
    deadline: Duration,
) -> Option<Duration> {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if !effects.recorded().is_empty() {
            return Some(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

/// A job enqueued while the queue is idle runs well inside the 30-second
/// backstop interval: only the `marula_jobs` notification can have woken it.
#[tokio::test]
async fn a_committed_job_insert_wakes_the_idle_queue() {
    let _serial = QUEUE_TEST_LOCK.lock().await;
    let (pool, database_url) = test_pool().await;
    let org = seed_queue_org(&pool, "wake").await;

    let wakeup = Arc::new(Notify::new());
    let listener = tokio::spawn(core_events::run_channel_wakeup_listener(
        database_url,
        vec![(core_events::JOBS_NOTIFY_CHANNEL, Arc::clone(&wakeup))],
    ));
    let effects = Arc::new(RecordingEffectApi::new(EffectOutcome::Applied));
    let counters = Arc::new(QueueCounters::default());
    let (shutdown_tx, shutdown) = watch::channel(false);
    let runner = tokio::spawn(run_queue(
        pool.clone(),
        SharedEffects(Arc::clone(&effects)),
        ReqwestSink::new(),
        None,
        10,
        300,
        QueuePacing::notified(Duration::from_secs(30), Arc::clone(&wakeup)),
        Arc::clone(&counters),
        shutdown,
    ));

    // Let LISTEN attach and the runner take its first (empty) tick.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let started = Instant::now();
    let job = enqueue_effect_job(&pool, org).await;
    let picked = wait_for_effect_call(&effects, Duration::from_secs(4)).await;
    let latency = started.elapsed();

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), runner).await;
    listener.abort();

    assert!(
        picked.is_some(),
        "the queue did not claim job {job} within 4s; the 30s backstop did not fire, so \
         the marula_jobs notification did not wake it"
    );
    assert!(
        latency < Duration::from_secs(3),
        "job {job} was claimed only after {latency:?}, which is not a wakeup"
    );
    assert_eq!(counters.done.load(std::sync::atomic::Ordering::Relaxed), 1);
}

/// With no listener the backstop poll still picks a job up inside
/// QUEUE_IDLE_MS, so a missed notification costs at most one interval.
#[tokio::test]
async fn the_backstop_poll_still_runs_with_the_listener_down() {
    let _serial = QUEUE_TEST_LOCK.lock().await;
    let (pool, _database_url) = test_pool().await;
    let org = seed_queue_org(&pool, "backstop").await;

    let effects = Arc::new(RecordingEffectApi::new(EffectOutcome::Applied));
    let counters = Arc::new(QueueCounters::default());
    let (shutdown_tx, shutdown) = watch::channel(false);
    let runner = tokio::spawn(run_queue(
        pool.clone(),
        SharedEffects(Arc::clone(&effects)),
        ReqwestSink::new(),
        None,
        10,
        300,
        QueuePacing::polling(Duration::from_millis(300)),
        Arc::clone(&counters),
        shutdown,
    ));

    // Let the first tick go empty and the runner enter its 300ms wait.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let job = enqueue_effect_job(&pool, org).await;
    let picked = wait_for_effect_call(&effects, Duration::from_secs(2)).await;

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), runner).await;

    assert!(
        picked.is_some(),
        "job {job} was not picked up by the backstop poll with no listener attached"
    );
    assert_eq!(counters.done.load(std::sync::atomic::Ordering::Relaxed), 1);
}
