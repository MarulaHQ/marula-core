//! worker — the background process host.
//!
//! Purpose: run every background loop Marula needs: the outbox→Redis
//! relay (`core_events::run_relay`), the notification email fan-out
//! consumer (noop transport until a real MailTransport is configured),
//! the outbound email send loop, the general job queue processor, the
//! periodic SLA evaluation sweep, and the automations stream consumer —
//! plus a health surface (`health`: `/livez`, `/readyz`, `/healthz`)
//! reflecting loop liveness and shutdown state. `marula-core-cli`
//! hosts this same library via `marula serve-worker`.
//!
//! Non-purpose: no domain writes — effects flow back through core-api's
//! internal surface (§4.1); the worker touches only its own queue tables,
//! and the email loop never touches Postgres at all.
//! Purpose: run the outbox→Redis relay (`core_events::run_relay`) as the
//! primary loop plus the notification email fan-out consumer and the
//! unified-search indexer consumer.
//!
//! The stop path is shared with core-api (`shutdown`): SIGINT or SIGTERM ends
//! every loop's claim along with the health surface, and the process exits
//! inside a bounded window rather than being killed mid-claim. `marula-core-cli`
//! hosts this same library via `marula serve-worker`.
//!
//! Non-purpose: no general job queue, webhook delivery, or SLA evaluation
//! — those are later-stage scope — and no direct database writes of its own
//! beyond what the relay's mark-published step performs (the search indexer
//! writes through core-api's internal effect surface, §4.1).

pub mod automations;
pub mod backup_health;
pub mod backup_verification_sweep;
pub mod capacity_watch;
pub mod config;
pub mod consumer;
pub mod csat;
pub mod data_retention_sweep;
pub mod decision;
pub mod dedupe_sweep;
pub mod delivery;
pub mod digest;
pub mod effects;
pub mod email;
pub mod embedding_reindex;
pub mod esign_sweep;
pub mod health;
pub mod internal_http;
pub mod mail_config;
pub mod notifier;
pub mod object_gc_sweep;
pub mod outbox_retention_sweep;
pub mod pm_sweep;
pub mod project_billing;
pub mod queue_runner;
pub mod reconcile;
pub mod reconnect;
pub mod restore_stream;
pub mod retrieval_watch;
pub mod rotation_sweep;
pub mod run_retention_sweep;
pub mod search_indexer;
pub mod shutdown;
pub mod sla_sweep;
pub mod stream_health;
pub mod time;
pub mod tls_watch;
pub mod usage_refresh_sweep;
pub mod webhook_out;
pub mod workflow;
pub mod workflow_schedule_sweep;

use anyhow::Context as _;
use axum::routing::get;
use axum::Router;
use core_events::Publisher;
use std::future::IntoFuture;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::watch;

/// Entries removed per `XTRIM` when clearing a pre-existing stream backlog at
/// startup. Sized so one pass is a few milliseconds of Valkey's single
/// threaded event loop rather than a visible stall.
const STREAM_TRIM_CHUNK: usize = 5_000;

/// Passes the startup backlog trim may spend, so a stream carrying hundreds of
/// millions of entries cannot turn worker startup into a long hang. The bound
/// on `XADD` keeps trimming afterwards; this only decides how much of an old
/// backlog is cleared eagerly.
const STREAM_TRIM_PASSES: usize = 200;

/// Runs the worker until `shutdown` fires: connects to Postgres and Redis,
/// spawns all background loops, and serves `/healthz` until then.
/// Installs the resolved retry matrix and seeds the jitter stream.
///
/// Idempotent by construction (`OnceLock`): in all-in-one mode core-api may
/// install first, and both resolve from the same environment. The seed matters
/// even though the matrix does not — two replicas started from the same image
/// must not sample the same jitter sequence, or they reconnect in lockstep.
pub fn install_retry(config: &config::WorkerConfig) {
    core_domain::retry::install(config.retry.matrix);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ u64::from(std::process::id());
    core_domain::retry::seed_jitter(seed);
}

/// Report a worker loop's exit at the level its cause deserves.
///
/// A planned drain is INFO. An exit with no shutdown request is ERROR and has
/// already flipped that loop's health flag, which is what makes the orchestrator
/// restart the container. Logging a drain as an error made a rolling deploy read
/// as a fault in the logs an operator was watching (Wave 62 lane
/// `p62-loop-transport`).
fn report_loop_exit(shutdown: &watch::Receiver<bool>, label: &str) {
    if *shutdown.borrow() {
        tracing::info!(loop_ = label, "loop stopped on shutdown");
    } else {
        tracing::error!(loop_ = label, "loop exited; reporting unhealthy");
    }
}

/// The consumer groups this process will own, in the same conditions the
/// spawns below use. `ensure_groups` runs this list before the relay can
/// publish a first entry, so no loop can create its group at `$` after those
/// entries already passed the tail.
fn consumer_groups_for(config: &config::WorkerConfig) -> Vec<&'static str> {
    let mut groups = Vec::new();
    if !config.roles.realtime() {
        return groups;
    }
    groups.push(notifier::CONSUMER_GROUP);
    if config.internal_token.is_some() {
        groups.push(search_indexer::CONSUMER_GROUP);
    }
    groups.push(automations::CONSUMER_GROUP);
    groups.push(csat::CONSUMER_GROUP);
    groups.push(project_billing::CONSUMER_GROUP);
    groups.push(webhook_out::CONSUMER_GROUP);
    groups.push(workflow::CONSUMER_GROUP);
    if config.decision_bot_user_id.is_some() {
        groups.push(decision::CONSUMER_GROUP);
    }
    groups
}

/// Awaits one startup attempt while observing shutdown. `None` means shutdown
/// was requested before or during the attempt, including when the attempt
/// finished after the flag flipped.
async fn during_shutdown<T>(
    shutdown: &mut watch::Receiver<bool>,
    attempt: impl std::future::Future<Output = T>,
) -> Option<T> {
    let attempt = std::pin::pin!(attempt);
    tokio::select! {
        _ = shutdown.changed() => None,
        result = attempt => {
            if *shutdown.borrow() || shutdown.has_changed().is_err() {
                None
            } else {
                Some(result)
            }
        }
    }
}

/// Retries `restore_stream::reconcile_if_requested` until it succeeds or
/// shutdown fires. Keeping the retry here lets an embedded all-in-one worker
/// recover after a transient Valkey/Postgres failure instead of exiting its
/// task while core-api keeps serving without background work. A marker whose
/// signature verified but whose timestamp is malformed is an operator error:
/// return it immediately so startup stops with an explicit fix-or-delete path
/// instead of retrying forever or silently skipping the restore.
async fn wait_for_restore_reconcile(
    pool: &sqlx::PgPool,
    redis_url: &str,
    retention_days: u64,
    restore_key: Option<&str>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<bool> {
    let mut backoff = reconnect::Reconnect::relay();
    loop {
        if *shutdown.borrow() || shutdown.has_changed().is_err() {
            return Ok(false);
        }
        let attempt = during_shutdown(
            &mut shutdown,
            restore_stream::reconcile_if_requested(pool, redis_url, retention_days, restore_key),
        )
        .await;
        match attempt {
            None => return Ok(false),
            Some(Ok(_)) => return Ok(true),
            Some(Err(error)) => {
                if error
                    .downcast_ref::<restore_stream::RestoreMarkerError>()
                    .is_some()
                {
                    return Err(error);
                }
                tracing::error!(
                    %error,
                    "restore stream reconciliation failed; retrying before startup"
                );
                if during_shutdown(&mut shutdown, tokio::time::sleep(backoff.next_delay()))
                    .await
                    .is_none()
                {
                    return Ok(false);
                }
            }
        }
    }
}

/// Retries consumer-group pre-creation until every group exists or shutdown
/// fires. The relay must not publish before the groups exist, and bounded
/// backoff lets both the standalone and all-in-one hosts recover when Valkey
/// rejects `XGROUP` temporarily (for example while a replica is read-only).
async fn wait_for_consumer_groups(
    redis_url: &str,
    groups: &[&'static str],
    mut shutdown: watch::Receiver<bool>,
) -> bool {
    if groups.is_empty() {
        return true;
    }
    let mut backoff = reconnect::Reconnect::relay();
    loop {
        if *shutdown.borrow() || shutdown.has_changed().is_err() {
            return false;
        }
        let attempt =
            during_shutdown(&mut shutdown, consumer::ensure_groups(redis_url, groups)).await;
        match attempt {
            None => return false,
            Some(Ok(())) => {
                tracing::info!(
                    groups = groups.len(),
                    "consumer groups ready before relay start"
                );
                return true;
            }
            Some(Err(error)) => {
                tracing::error!(
                    %error,
                    "consumer group pre-creation failed; retrying before relay start"
                );
                if during_shutdown(&mut shutdown, tokio::time::sleep(backoff.next_delay()))
                    .await
                    .is_none()
                {
                    return false;
                }
            }
        }
    }
}

pub async fn run(
    config: config::WorkerConfig,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // Retain the internal CA before loop clients are constructed; the read is
    // off the runtime worker so request/loop startup never blocks on it.
    if let Err(error) = tokio::task::spawn_blocking(core_tls::trust::preload_http_ca).await {
        tracing::warn!(%error, "internal CA preload task failed");
    }
    // Transport posture before anything connects: the relay's pool and its ONE
    // LISTEN connection are both Postgres clients, and a URL that still says
    // `prefer` (or names no mode at all) falls back to plaintext silently. The
    // outbox publisher and every consumer dial Valkey too.
    core_db::transport_tls::require_postgres_tls([
        ("DATABASE_URL", Some(config.database_url.as_str())),
        (
            "MARULA_LISTEN_DATABASE_URL",
            config.listen_database_url.as_deref(),
        ),
    ])
    .map_err(anyhow::Error::msg)?;
    core_db::transport_tls::require_redis_tls([("REDIS_URL", Some(config.redis_url.as_str()))])
        .map_err(anyhow::Error::msg)?;
    if let core_store::StoreChoice::S3(cfg) = &config.object_store {
        core_db::transport_tls::require_s3_tls([("S3_ENDPOINT", cfg.endpoint.as_deref())])
            .map_err(anyhow::Error::msg)?;
    }
    if let core_mail::TransportKind::Smtp { host, tls, .. } = &config.email.transport_kind {
        core_db::transport_tls::require_smtp_tls(
            "smtp",
            Some(tls.mode.as_str()),
            Some(host.as_str()),
        )
        .map_err(anyhow::Error::msg)?;
    }
    let otlp = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok();
    core_db::transport_tls::require_http_tls([
        ("CORE_API_URL", Some(config.email.core_api_url.as_str())),
        ("INTERNAL_API_URL", Some(config.internal_api_url.as_str())),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", otlp.as_deref()),
    ])
    .map_err(anyhow::Error::msg)?;
    install_retry(&config);
    // The embedding model is an instance choice (Wave 52 lane R14). Resolving it
    // here is not the worker's job — core-api embeds — but both processes read
    // the same levers, and a worker that disagrees with the API about the model
    // would queue re-index runs into a space nobody writes. A broken selection
    // therefore refuses boot; a floor shortfall only warns, because in a split
    // deployment the model runs on the API's host and this box's memory says
    // nothing about whether it fits there.
    match core_domain::embedding::resolve_instance(&|key: &str| std::env::var(key).ok()) {
        Ok((selection, host)) => tracing::info!(
            model = %selection.entry.id,
            space = %selection.space_id(),
            provider = %selection.provider,
            cores = host.cores,
            ram_mb = ?host.ram_mb,
            "embedding model resolved (the worker never calls it; core-api does)"
        ),
        Err(core_domain::embedding::InstanceError::Selection(error)) => {
            return Err(anyhow::Error::msg(error.to_string()));
        }
        Err(error @ core_domain::embedding::InstanceError::Floor(_)) => tracing::warn!(
            %error,
            "this host cannot host the selected embedding model; expected when the model \
             runs on another host, and core-api refuses its own boot if it does not fit"
        ),
    }
    let pool = core_db::connect_with(
        &config.database_url,
        core_db::PoolConfig {
            max_connections: config.db_pool_max,
            acquire_timeout: std::time::Duration::from_secs(core_db::DEFAULT_ACQUIRE_TIMEOUT_SECS),
            statement_cache_capacity: config.statement_cache_capacity,
        },
    )
    .await
    .context(
        "worker: connecting to Postgres — check DATABASE_URL and that the \
         database is reachable (dev compose: `docker compose up -d postgres`)",
    )?;
    tracing::info!(
        statement_cache_capacity = config.statement_cache_capacity,
        "database statement cache configured"
    );
    let publisher = {
        // The stream is bounded by COUNT, and the bound is applied on every
        // XADD (Wave 52 lane P1). Read the reason in
        // `core_events::DEFAULT_STREAM_MAXLEN`: the shipped Valkey refuses
        // writes once it hits its memory ceiling, so an unbounded stream does
        // not grow slowly — it stops the entire event pipeline at once.
        let bound = core_events::StreamBound::from_entries(config.stream_maxlen);
        if core_events::StreamBound::was_clamped(config.stream_maxlen) {
            tracing::warn!(
                configured = config.stream_maxlen,
                resolved = bound.maxlen(),
                "MARULA_EVENT_STREAM_MAXLEN below the floor; clamped"
            );
        }
        let mut publisher = Publisher::connect_bounded(&config.redis_url, bound)
            .await
            .context(
                "worker: connecting to Redis — check REDIS_URL and that Redis is \
                 reachable (dev compose: `docker compose up -d redis`); the relay \
                 and automations loops cannot run without it",
            )?;
        tracing::info!(
            stream_maxlen = bound.maxlen(),
            "event stream bound resolved"
        );

        // Reconcile a restored database with the retained stream BEFORE
        // trimming applies the stream bound: trimming first could discard
        // valid pre-recovery entries that reconciliation must preserve.
        if !wait_for_restore_reconcile(
            &pool,
            &config.redis_url,
            config.outbox_retention.retention_days,
            config.restore_key.as_deref(),
            shutdown.clone(),
        )
        .await?
        {
            return Ok(());
        }

        // Clear any backlog a previous unbounded build left in the stream, in
        // bounded chunks, BEFORE the relay starts writing: the first XADD
        // would otherwise carry the whole trim itself and block Valkey for its
        // duration. A failure here is not fatal — the bound on XADD still
        // applies — so it is logged and the worker starts anyway.
        match publisher
            .drain_backlog(STREAM_TRIM_CHUNK, STREAM_TRIM_PASSES)
            .await
        {
            Ok((0, _)) => {}
            Ok((removed, settled)) => {
                if settled {
                    tracing::info!(removed, "trimmed a pre-existing event-stream backlog");
                } else {
                    tracing::warn!(
                        removed,
                        "event-stream backlog not fully trimmed; the next publishes continue"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(%error, "event-stream backlog trim failed; continuing");
            }
        }
        publisher
    };
    tracing::info!("worker connected; starting background loops");

    // Workflow template catalogue reconciliation (#539): existing orgs get
    // any newly shipped default templates installed idempotently at upgrade,
    // while org copies with local edits are never overwritten. A failure is
    // logged and does not stop the worker; the next boot retries because the
    // org's synced digest only advances on success.
    match core_db::workflow_templates::sync_all_org_templates(&pool).await {
        Ok(installed) => tracing::info!(installed, "workflow template catalogue synced"),
        Err(error) => tracing::warn!(%error, "workflow template catalogue sync failed"),
    }
    tracing::info!(
        roles = config.roles.label(),
        relay_wakeup = config.relay_wakeup,
        relay_poll_ms = config.relay_poll_ms,
        queue_wakeup = config.queue_wakeup,
        queue_idle_ms = config.queue_idle_ms,
        "worker loop groups"
    );
    // The retention matrix is the answer to "what does this instance keep", so
    // it is read out once at boot rather than discovered by reading nine modules
    // or waiting for the first delete. A refused override is a warning, not a
    // silent adjustment.
    for warning in &config.data_retention.plan.warnings {
        tracing::warn!(%warning, "retention setting refused");
    }
    tracing::info!(
        profile = config.data_retention.plan.profile.as_str(),
        audit_events_days = config
            .data_retention
            .plan
            .window("audit_events")
            .map(|w| w.days),
        attempt_log_days = config
            .data_retention
            .plan
            .window("auth_attempt_log")
            .map(|w| w.days),
        interval_secs = config.data_retention.interval_secs,
        "retention matrix resolved"
    );
    if config.object_gc.mode != object_gc_sweep::GcMode::Off {
        for warning in &config.object_gc.warnings {
            tracing::warn!(%warning, "object gc setting refused");
        }
        tracing::info!(
            mode = ?config.object_gc.mode,
            grace_hours = config.object_gc.grace.as_secs() / 3600,
            store = ?config.object_store,
            "object integrity pass configured"
        );
    }

    let relay_alive = Arc::new(AtomicBool::new(true));
    // Create every stream group at the tail before the relay can publish the
    // first entry. A loop that created its own group after a relay write would
    // start at `$` and skip that entry permanently. Retrying with backoff keeps
    // an all-in-one host's embedded worker alive through a transient Valkey
    // outage instead of leaving the API serving without background work.
    let consumer_groups = consumer_groups_for(&config);
    if !wait_for_consumer_groups(&config.redis_url, &consumer_groups, shutdown.clone()).await {
        return Ok(());
    }
    // One direct LISTEN connection for the realtime loops that use wakeups:
    // `marula_events` wakes the outbox relay and `marula_jobs` wakes the job
    // queue. A direct connection on purpose: a LISTEN is session state, and a
    // transaction pooler hands the server connection to the next client.
    let relay_wakeup = config
        .relay_wakeup
        .then(|| Arc::new(tokio::sync::Notify::new()));
    let queue_wakeup =
        (config.queue_wakeup && config.roles.queue()).then(|| Arc::new(tokio::sync::Notify::new()));
    if config.roles.realtime() && (relay_wakeup.is_some() || queue_wakeup.is_some()) {
        let mut channels: Vec<(&'static str, Arc<tokio::sync::Notify>)> = Vec::new();
        if let Some(wakeup) = &relay_wakeup {
            channels.push((core_events::NOTIFY_CHANNEL, Arc::clone(wakeup)));
        }
        if let Some(wakeup) = &queue_wakeup {
            channels.push((core_events::JOBS_NOTIFY_CHANNEL, Arc::clone(wakeup)));
        }
        tokio::spawn(core_events::run_channel_wakeup_listener(
            config.listen_url().to_string(),
            channels,
        ));
    }
    if config.roles.realtime() {
        // Wakeup path (Wave 52 lane P4): migration 0068 fires a notification
        // inside the committing transaction, so the relay runs on the event
        // rather than on a 250 ms poll. `relay_poll_ms` is the backstop for
        // the reconnect window, not the delivery path.
        let pacing = if let Some(wakeup) = &relay_wakeup {
            tracing::info!(
                channel = core_events::NOTIFY_CHANNEL,
                safety_poll_ms = config.relay_poll_ms,
                "outbox relay is notification-driven"
            );
            core_events::RelayPacing::notified(
                std::time::Duration::from_millis(config.relay_poll_ms),
                Arc::clone(wakeup),
            )
        } else {
            tracing::info!(
                poll_ms = config.relay_poll_ms,
                "outbox relay polls only (MARULA_RELAY_WAKEUP is off)"
            );
            core_events::RelayPacing::polling(std::time::Duration::from_millis(
                config.relay_poll_ms,
            ))
        };
        let relay = tokio::spawn(core_events::run_relay(
            pool.clone(),
            publisher,
            config.relay_batch,
            pacing,
        ));
        // Flip the health flag if the loop ever exits (it only can by
        // panicking); /healthz then reports unhealthy so the orchestrator
        // restarts the container.
        let relay_alive = Arc::clone(&relay_alive);
        tokio::spawn(async move {
            let _ = relay.await;
            relay_alive.store(false, Ordering::Relaxed);
            tracing::error!("relay loop exited; reporting unhealthy");
        });
    }

    // Notification email fan-out (Wave 34 lane 8): the worker decides WHO
    // gets mail (prefs + quiet hours), core-api renders the branded wrapper
    // and enqueues it onto the outbound ledger — so notification mail gets
    // retries and a delivery state like every other message.
    if config.roles.realtime() {
        tokio::spawn(notifier::run_notifier(
            pool.clone(),
            config.redis_url.clone(),
            Arc::new(notifier::HttpNotificationSink::new(
                config.internal_api_url.clone(),
                config.internal_token.clone(),
            )),
            shutdown.clone(),
        ));
    }

    // Outbound email send loop: transports resolve PER ORG at send time
    // (settings + sealed credential; env transport is the fallback).
    let email_alive = Arc::new(AtomicBool::new(true));
    let transport = core_mail::build_transport(&config.email.transport_kind);
    let mail_resolver: Arc<dyn mail_config::OrgMailResolver> =
        Arc::new(mail_config::DbOrgMailResolver::new(
            pool.clone(),
            config.webhook_secret_key.clone(),
            config.email.transport_kind.clone(),
            config.email.smtp_tls.clone(),
        ));
    if config.roles.realtime() {
        let email_alive = Arc::clone(&email_alive);
        let email_config = config.email.clone();
        let email_resolver = Arc::clone(&mail_resolver);
        let email_shutdown = shutdown.clone();
        tokio::spawn(async move {
            email::run_email_loop(email_config, email_resolver, email_shutdown).await;
            email_alive.store(false, Ordering::Relaxed);
        });
    }

    // Daily digest sweep (Wave 34 lane 8): opted-in users get one email at
    // their chosen local hour; core-api owns the once-per-day marker.
    if config.roles.housekeeping() {
        tokio::spawn(digest::run_digest_loop(
            pool.clone(),
            digest::DigestLoopConfig {
                core_api_url: config.internal_api_url.clone(),
                internal_token: config.internal_token.clone(),
                poll_secs: std::env::var("DIGEST_POLL_SECS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(900),
            },
            shutdown.clone(),
        ));
    }

    // Scheduled report delivery (the private build tracker R4): transport-unset deploys
    // run the LEDGERED log-skip none mode — schedules still advance and
    // every run stays visible, so this loop has no disable switch.
    let delivery_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let delivery_alive = Arc::clone(&delivery_alive);
        let delivery_pool = pool.clone();
        let database_url = config.database_url.clone();
        let delivery_transport = Arc::clone(&transport);
        let transport_kind = config.email.transport_kind.clone();
        let delivery_config = config.delivery.clone();
        let delivery_shutdown = shutdown.clone();
        tokio::spawn(async move {
            delivery::run_delivery_loop(
                delivery_pool,
                database_url,
                delivery_transport,
                transport_kind,
                delivery_config,
                delivery_shutdown,
            )
            .await;
            delivery_alive.store(false, Ordering::Relaxed);
        });
    }

    // Missing-time EOD nudge scheduler (disabled cleanly when the shared
    // internal token is unset — same none-mode as the email loop).
    let time_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let time_alive = Arc::clone(&time_alive);
        let time_config = config.time.clone();
        let time_pool = pool.clone();
        let time_shutdown = shutdown.clone();
        tokio::spawn(async move {
            time::run_time_loop(time_pool, time_config, time_shutdown).await;
            time_alive.store(false, Ordering::Relaxed);
        });
    }

    // Unified-search indexing: consumes domain events and pushes index
    // writes through core-api's internal effect surface. Disabled cleanly
    // when no internal token is configured (fail-closed on both sides).
    if config.roles.realtime() {
        if let Some(token) = &config.internal_token {
            let sink = search_indexer::HttpIndexSink::new(&config.internal_api_url, token);
            tokio::spawn(search_indexer::run_search_indexer(
                pool.clone(),
                config.clone(),
                sink,
                shutdown.clone(),
            ));
            tracing::info!("search indexer enabled (pushing through core-api)");
        } else {
            tracing::info!("search indexer disabled: MARULA_INTERNAL_TOKEN not configured");
        }
    }

    // General job queue: claims durable jobs and applies them through
    // core-api's internal machine surface (plus signed webhook delivery).
    let queue_alive = Arc::new(AtomicBool::new(true));
    let counters = Arc::new(queue_runner::QueueCounters::default());
    if config.roles.queue() {
        let effect_api = effects::ReqwestEffectApi::new(
            config.internal_api_url.clone(),
            config.internal_token.clone(),
        );
        let alive = Arc::clone(&queue_alive);
        let counters = Arc::clone(&counters);
        let pool = pool.clone();
        let shutdown = shutdown.clone();
        let batch = config.queue_batch;
        // Never reclaim an in-flight job before the longest internal effect
        // timeout (the 180 s e-signature seam) plus a safety margin; a smaller
        // configured threshold would let a second worker take the same job
        // while the first call is still running. The queue also renews each
        // job lease right before running it, so time spent waiting in a batch
        // comes out of its own lease.
        let stale = config.queue_stale_after_secs.max(210);
        let idle_ms = config.queue_idle_ms;
        let secret_key = config.webhook_secret_key.clone();
        let seen = shutdown.clone();
        let queue_pacing = if let Some(wakeup) = &queue_wakeup {
            tracing::info!(
                channel = core_events::JOBS_NOTIFY_CHANNEL,
                safety_poll_ms = idle_ms,
                "job queue is notification-driven"
            );
            queue_runner::QueuePacing::notified(
                std::time::Duration::from_millis(idle_ms.max(1)),
                Arc::clone(wakeup),
            )
        } else {
            tracing::info!(
                poll_ms = idle_ms,
                "job queue polls only (MARULA_QUEUE_WAKEUP is off)"
            );
            queue_runner::QueuePacing::polling(std::time::Duration::from_millis(idle_ms.max(1)))
        };
        tokio::spawn(async move {
            queue_runner::run_queue(
                pool,
                effect_api,
                webhook_out::ReqwestSink::new(),
                secret_key,
                batch,
                stale,
                queue_pacing,
                counters,
                shutdown,
            )
            .await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "queue loop");
        });
    }

    // SLA evaluation sweep: DB-clock-driven ladder decisions → verdict jobs.
    let sla_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let alive = Arc::clone(&sla_alive);
        let pool = pool.clone();
        let shutdown = shutdown.clone();
        let seen = shutdown.clone();
        tokio::spawn(async move {
            sla_sweep::run_sla_sweep(pool, config.eval_interval_secs, 200, shutdown).await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "sla sweep");
        });
    }

    // Automations consumer: event stream → matched rules → effect jobs.
    let auto_alive = Arc::new(AtomicBool::new(true));
    if config.roles.realtime() {
        let alive = Arc::clone(&auto_alive);
        let pool = pool.clone();
        let redis_url = config.redis_url.clone();
        let shutdown = shutdown.clone();
        let seen = shutdown.clone();
        tokio::spawn(async move {
            automations::run_automations(pool, redis_url, shutdown).await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "automations loop");
        });
    }

    // CSAT surveys on resolution: ticket.closed → policy
    // (send-on-resolve, per-client interval, quiet hours) → core-api-rendered
    // tokenized mail. Disabled cleanly when no internal token is configured.
    let csat_alive = Arc::new(AtomicBool::new(true));
    if config.roles.realtime() {
        let alive = Arc::clone(&csat_alive);
        let pool = pool.clone();
        let redis_url = config.redis_url.clone();
        let csat_config = csat::CsatLoopConfig {
            core_api_url: config.internal_api_url.clone(),
            internal_token: config.internal_token.clone(),
            deferred_sweep: !config.roles.drain(),
        };
        let shutdown = shutdown.clone();
        let seen = shutdown.clone();
        tokio::spawn(async move {
            csat::run_csat(pool, redis_url, csat_config, shutdown).await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "csat loop");
        });
    }

    // Project billing releases (Wave 39 lane 4): project.milestone_completed
    // + phase-completed fees → project_billing_releases ledger rows; the
    // invoice run consumes the ledger (durable consumer group, at-least-once
    // with ledger-side idempotency). No internal token needed: it writes
    // only its own ledger inserts through core_db.
    if config.roles.realtime() {
        let pool = pool.clone();
        let redis_url = config.redis_url.clone();
        let shutdown = shutdown.clone();
        let seen = shutdown.clone();
        tokio::spawn(async move {
            project_billing::run_project_billing(pool, redis_url, shutdown).await;
            report_loop_exit(&seen, "project_billing loop");
        });
    }

    // Workflow schedule sweep (issue #525): claims due workflow schedules on
    // the existing queue, records the slot ledger and outbox events, and
    // skips missed slots without replaying a backlog.
    if config.roles.housekeeping() {
        let schedule_pool = pool.clone();
        let schedule_shutdown = shutdown.clone();
        let seen = schedule_shutdown.clone();
        let interval_secs = config.eval_interval_secs.max(5);
        tokio::spawn(async move {
            workflow_schedule_sweep::run_workflow_schedule_sweep(
                schedule_pool,
                interval_secs,
                schedule_shutdown,
            )
            .await;
            report_loop_exit(&seen, "workflow schedule sweep");
        });

        let verification_pool = pool.clone();
        let verification_shutdown = shutdown.clone();
        let verification_seen = verification_shutdown.clone();
        let verification_interval = config.eval_interval_secs.max(5);
        tokio::spawn(async move {
            backup_verification_sweep::run_backup_verification_sweep(
                verification_pool,
                verification_interval,
                verification_shutdown,
            )
            .await;
            report_loop_exit(&verification_seen, "backup verification sweep");
        });
    }

    // PM-schedule tick (Wave 11 lane 9): claims due recurring-ticket
    // schedules, stamps the next occurrence, enqueues pm.generate jobs.
    let pm_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let alive = Arc::clone(&pm_alive);
        let pm_pool = pool.clone();
        let pm_shutdown = shutdown.clone();
        let seen = pm_shutdown.clone();
        tokio::spawn(async move {
            pm_sweep::run_pm_sweep(pm_pool, config.eval_interval_secs, pm_shutdown).await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "pm sweep");
        });
    }

    // Secret-rotation reminders (Wave 19 lane 3): claims due rotate_at
    // rows across both vault subjects, enqueues secrets.rotation jobs.
    let rotation_alive = Arc::new(AtomicBool::new(true));
    // Org usage refresh (Wave 47 lane A6, migration 0131): keeps the
    // materialized usage table's per-org rows within one interval of the
    // read-model view. Declared with the other liveness flags because
    // /healthz reads it long after the block below has closed.
    let usage_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let alive = Arc::clone(&usage_alive);
        let usage_pool = pool.clone();
        let usage_shutdown = shutdown.clone();
        let interval_secs = config.usage_refresh_secs;
        let seen = usage_shutdown.clone();
        tokio::spawn(async move {
            usage_refresh_sweep::run_usage_refresh_sweep(usage_pool, interval_secs, usage_shutdown)
                .await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "org usage refresh sweep");
        });
    }
    // Workflow run-ledger retention (Wave 43 lane 14): one housekeeping pass
    // per interval that prunes each org's finished runs past its own window.
    // Declared here with the other liveness flags because /healthz reads it
    // long after the block below has closed.
    let retention_alive = Arc::new(AtomicBool::new(true));
    // Event-outbox retention (Wave 52 lane P1): declared alongside, for the
    // same reason — /healthz reads it long after the spawn block closes.
    let outbox_alive = Arc::new(AtomicBool::new(true));
    // The retention MATRIX (Wave 52 lane R6) — ten tables, two mechanisms —
    // and the object-integrity pass that reclaims bytes. Separate flags from
    // the run-ledger `retention_alive` above because they are separate loops: a
    // single flag for three sweeps would hide which one died.
    let matrix_alive = Arc::new(AtomicBool::new(true));
    let object_gc_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let alive = Arc::clone(&rotation_alive);
        let rot_pool = pool.clone();
        let rot_shutdown = shutdown.clone();
        let seen = rot_shutdown.clone();
        tokio::spawn(async move {
            rotation_sweep::run_rotation_sweep(rot_pool, config.eval_interval_secs, rot_shutdown)
                .await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "rotation sweep");
        });
        // Workflow run-ledger retention (Wave 43 lane 14): one housekeeping
        // pass per interval that prunes each org's finished runs past its
        // own window. No internal token and no effect calls — a purge is
        // housekeeping, never a domain effect.
        {
            let alive = Arc::clone(&retention_alive);
            let retention_pool = pool.clone();
            let retention_shutdown = shutdown.clone();
            let interval_secs = config.retention_sweep_secs;
            let seen = retention_shutdown.clone();
            tokio::spawn(async move {
                run_retention_sweep::run_run_retention_sweep(
                    retention_pool,
                    interval_secs,
                    retention_shutdown,
                )
                .await;
                alive.store(false, Ordering::Relaxed);
                report_loop_exit(&seen, "run retention sweep");
            });
        }

        // Event-outbox retention (Wave 52 lane P1): the same shape for the
        // other table that grew forever. Only PUBLISHED rows are eligible —
        // an unpublished row is an event the relay still owes a consumer.
        {
            let alive = Arc::clone(&outbox_alive);
            let outbox_pool = pool.clone();
            let outbox_shutdown = shutdown.clone();
            let retention = config.outbox_retention;
            let seen = outbox_shutdown.clone();
            tokio::spawn(async move {
                outbox_retention_sweep::run_outbox_retention_sweep(
                    outbox_pool,
                    retention,
                    outbox_shutdown,
                )
                .await;
                alive.store(false, Ordering::Relaxed);
                report_loop_exit(&seen, "outbox retention sweep");
            });
        }

        // Retention matrix (Wave 52 lane R6): partition maintenance first (the
        // only step whose failure refuses an INSERT), then one batched delete
        // per windowed table. Housekeeping-only: the drops and deletes must not
        // run on three replicas.
        {
            let alive = Arc::clone(&matrix_alive);
            let matrix_pool = pool.clone();
            let matrix_shutdown = shutdown.clone();
            let retention = config.data_retention.clone();
            let seen = matrix_shutdown.clone();
            tokio::spawn(async move {
                data_retention_sweep::run_data_retention_sweep(
                    matrix_pool,
                    retention,
                    matrix_shutdown,
                )
                .await;
                alive.store(false, Ordering::Relaxed);
                report_loop_exit(&seen, "data retention sweep");
            });
        }

        // Embedding re-index (Wave 52 lane R14): the clock behind an embedding
        // model change. Housekeeping only — two sweeps would lease the same runs
        // — and it needs core-api's internal surface, because core-api owns every
        // vector write. Without a token the job is skipped rather than failed:
        // search keeps working, and the runs stay queued for when it is set.
        match &config.internal_token {
            Some(token) => {
                let client: std::sync::Arc<dyn embedding_reindex::BackfillClient> =
                    std::sync::Arc::new(embedding_reindex::HttpBackfillClient::new(
                        &config.internal_api_url,
                        token,
                    ));
                let reindex_pool = pool.clone();
                let reindex_shutdown = shutdown.clone();
                let policy = config.embedding_reindex;
                tokio::spawn(async move {
                    embedding_reindex::run(reindex_pool, policy, client, reindex_shutdown).await;
                });
            }
            None => tracing::info!(
                "embedding re-index disabled: MARULA_INTERNAL_TOKEN is unset, so the worker \
                 cannot reach core-api's backfill surface"
            ),
        }

        // Retrieval distribution (Wave 52 lane R15): per-tenant embedding counts
        // as `marula.embedding.count{org}`. Housekeeping only, and it changes no
        // mode — the count is the evidence an operator needs to decide whether
        // the exact vector scan still fits a tenant.
        {
            let watch_pool = pool.clone();
            let watch_shutdown = shutdown.clone();
            let interval = config.retrieval_watch_secs;
            tokio::spawn(async move {
                retrieval_watch::run(watch_pool, interval, watch_shutdown).await;
            });
        }

        // Certificate expiry/validity gauges (issue #390): read the key-free
        // public certificate copy when the process is given one. Off for a
        // checkout and plaintext install, where none is configured.
        if let Some(public_dir) = tls_watch::public_dir() {
            let interval = tls_watch::interval();
            let tls_shutdown = shutdown.clone();
            tokio::spawn(async move {
                tls_watch::run(public_dir, interval, tls_shutdown).await;
            });
        }

        // Object-store integrity (Wave 52 lane R6): off unless
        // `MARULA_OBJECT_GC` asks for it, because the pass deletes bytes and the
        // worker host has to be looking at the same store core-api writes.
        if config.object_gc.mode != object_gc_sweep::GcMode::Off {
            let alive = Arc::clone(&object_gc_alive);
            let gc_pool = pool.clone();
            let gc_shutdown = shutdown.clone();
            let gc_config = config.object_gc.clone();
            let choice = config.object_store.clone();
            let store = tokio::task::spawn_blocking(move || core_store::build(&choice))
                .await
                .context("worker: building the object store for the integrity pass")?;
            let seen = gc_shutdown.clone();
            tokio::spawn(async move {
                object_gc_sweep::run_object_gc(gc_pool, store, gc_config, gc_shutdown).await;
                alive.store(false, Ordering::Relaxed);
                report_loop_exit(&seen, "object integrity pass");
            });
        }

        // Jev intelligent-dedupe scheduled passes (Wave 22 lane 2): claims due
        // `dedupe_workflows` orgs and dispatches the internal run seam (the
        // runner itself is core-api's; this loop never touches domain tables).
        {
            let effects = std::sync::Arc::new(effects::ReqwestEffectApi::new(
                config.internal_api_url.clone(),
                config.internal_token.clone(),
            ));
            let dedupe_pool = pool.clone();
            let dedupe_shutdown = shutdown.clone();
            tokio::spawn(async move {
                dedupe_sweep::run_dedupe_sweep(
                    dedupe_pool,
                    effects,
                    config.eval_interval_secs,
                    dedupe_shutdown,
                )
                .await;
            });
        }

        // E-signature reconciliation + temp-upload cleanup (issue #406):
        // posts the internal seams per org and once for cleanup; core-api
        // owns every provider call and domain write.
        {
            let effects = std::sync::Arc::new(effects::ReqwestEffectApi::new(
                config.internal_api_url.clone(),
                config.internal_token.clone(),
            ));
            let esign_pool = pool.clone();
            let esign_shutdown = shutdown.clone();
            let seen = esign_shutdown.clone();
            tokio::spawn(async move {
                esign_sweep::run_esign_sweep(
                    esign_pool,
                    effects,
                    config.eval_interval_secs,
                    esign_shutdown,
                )
                .await;
                report_loop_exit(&seen, "e-sign sweep");
            });
        }
    }

    // Reconciliation (Wave 52 lane R4): the four repairs nothing re-attempts on
    // its own — the search index's missing rows, dead stream entries, parked
    // runs whose wake job died, and each consumer group's distance from the
    // stream's bounds. Housekeeping, and for a second reason beyond the usual
    // one: two reconcilers replaying the same dead event would double the
    // work, and the dead set is small enough that a duplicate is invisible.
    let reconcile_alive = Arc::new(AtomicBool::new(true));
    if config.roles.housekeeping() {
        let alive = Arc::clone(&reconcile_alive);
        let reconcile_pool = pool.clone();
        // The index backfill needs core-api's internal surface, exactly like
        // the indexer does; without a token the pass is skipped and the other
        // three still run.
        let reconcile_sink = config
            .internal_token
            .as_ref()
            .map(|token| search_indexer::HttpIndexSink::new(&config.internal_api_url, token));
        let reconcile_config = config.reconcile.clone();
        let reconcile_redis = config.redis_url.clone();
        let reconcile_shutdown = shutdown.clone();
        let seen = reconcile_shutdown.clone();
        tokio::spawn(async move {
            reconcile::run_reconcile(
                reconcile_pool,
                reconcile_config,
                reconcile_sink,
                reconcile_redis,
                reconcile_shutdown,
            )
            .await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "reconcile loop");
        });
    }

    // Signed-webhook delivery consumer: event stream → matched
    // subscriptions → durable webhook.deliver jobs (processed by the
    // queue runner above).
    let webhooks_alive = Arc::new(AtomicBool::new(true));
    if config.roles.realtime() {
        let alive = Arc::clone(&webhooks_alive);
        let webhook_pool = pool.clone();
        let webhook_redis = config.redis_url.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            webhook_out::run_webhook_out(webhook_pool, webhook_redis, shutdown).await;
            alive.store(false, Ordering::Relaxed);
            tracing::error!("webhooks-out loop exited; reporting unhealthy");
        });
    }

    // Decision surfaces' stream consumer (Wave 23 lane 3): composes
    // state from event envelopes and dispatches ONE speculative fan-out
    // per trigger through core-api's internal decision seam. Disabled
    // cleanly (none mode) when no bot principal is configured — surfaces
    // act exactly as they would without a decision model.
    if config.roles.realtime() {
        if config.decision_bot_user_id.is_some() {
            let fan_out: std::sync::Arc<dyn decision::DecisionFanOut> =
                std::sync::Arc::new(decision::ReqwestFanOut::new(
                    config.internal_api_url.clone(),
                    config.internal_token.clone(),
                ));
            tokio::spawn(decision::run_decision_triage(
                pool.clone(),
                config.clone(),
                fan_out,
                shutdown.clone(),
            ));
            tracing::info!("decision triage enabled (dispatching through core-api)");
        } else {
            tracing::info!("decision triage disabled: MARULA_DECISION_BOT_USER_ID not configured");
        }
    }

    // Workflow executor stream consumer (Wave 43 lane 15): matches each
    // envelope against enabled workflow documents (to START runs) and
    // against parked runs waiting on the event type (to WAKE them), durable
    // against the shared queue. Node effects cross to core-api org-scoped.
    let workflow_alive = Arc::new(AtomicBool::new(true));
    if config.roles.realtime() {
        let alive = Arc::clone(&workflow_alive);
        let workflow_pool = pool.clone();
        let workflow_redis = config.redis_url.clone();
        let shutdown = shutdown.clone();
        let seen = shutdown.clone();
        tokio::spawn(async move {
            workflow::run_workflow_stream(workflow_pool, workflow_redis, shutdown).await;
            alive.store(false, Ordering::Relaxed);
            report_loop_exit(&seen, "workflow loop");
        });
    }

    let health = Arc::new(health::HealthFlags {
        relay_alive,
        email_alive,
        time_alive,
        queue_alive,
        sla_alive,
        automations_alive: auto_alive,
        webhooks_alive,
        delivery_alive,
        pm_alive,
        rotation_alive,
        retention_alive,
        outbox_alive,
        matrix_alive,
        object_gc_alive,
        reconcile_alive,
        usage_alive,
        workflow_alive,
        roles: config.roles,
        email_enabled: config.email.internal_token.is_some(),
        time_enabled: config.time.internal_token.is_some(),
        object_gc_enabled: config.object_gc.mode != object_gc_sweep::GcMode::Off,
        // Readiness goes to 503 the moment the shared flag flips, before this
        // task has finished waiting on anything: a drain must stop NEW probes
        // succeeding first and only then spend the window.
        draining: shutdown.clone(),
    });
    // The search indexer is spawned once, above, with the other real-time
    // consumers. A second identical spawn used to sit here: it read the same
    // stream with a plain XREAD (no consumer group), so both instances
    // indexed every event — duplicate work on the hottest loop in the
    // process. Removed rather than gated.

    let app = Router::new()
        .route("/livez", get(health::livez))
        .route("/readyz", get(health::readyz))
        .route("/healthz", get(health::healthz))
        .with_state(Arc::clone(&health));
    let listener = tokio::net::TcpListener::bind(&config.bind_addr)
        .await
        .with_context(|| {
            format!(
                "worker: binding health endpoint on {} — another process may \
             already hold the port; check BIND_ADDR",
                config.bind_addr
            )
        })?;
    tracing::info!(addr = %config.bind_addr, "worker health endpoint listening");

    // Drain contract (see `shutdown`): the flag ends the loops' claims, then
    // the window decides what finished and what is cut. The report names the
    // loops this process owns; the ones without a liveness flag are listed
    // separately rather than quietly omitted.
    let window = shutdown::grace_window();
    let drain = {
        let health = Arc::clone(&health);
        let shutdown = shutdown.clone();
        async move {
            shutdown::wait(shutdown).await;
            let owed = health.owned_loops();
            let cut = shutdown::wait_until_idle(window, || health.still_running()).await;
            let report = shutdown::DrainReport::new(window, &owed, cut);
            shutdown::log_drain(&report, "worker");
            tracing::info!(
                loops = ?health::UNTRACKED_LOOPS,
                "loops without a liveness flag are not in the drain report above"
            );
        }
    };
    let serving = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown::wait(shutdown))
        .into_future();
    tokio::pin!(drain);
    tokio::pin!(serving);
    tokio::select! {
        result = &mut serving => result?,
        _ = &mut drain => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config_with(vars: &[(&str, &str)]) -> config::WorkerConfig {
        let vars: HashMap<&str, String> = vars
            .iter()
            .map(|(key, value)| (*key, (*value).to_string()))
            .collect();
        config::WorkerConfig::from_lookup(|key| vars.get(key).cloned())
    }

    #[test]
    fn consumer_groups_match_the_realtime_spawns() {
        assert!(
            consumer_groups_for(&config_with(&[("WORKER_ROLES", "housekeeping")])).is_empty(),
            "housekeeping runs no stream consumers"
        );

        let plain = consumer_groups_for(&config_with(&[]));
        assert_eq!(plain.len(), 6);
        assert_eq!(
            consumer_groups_for(&config_with(&[("WORKER_ROLES", "drain")])).len(),
            6,
            "drain mode still pre-creates every relay consumer group"
        );
        assert!(plain.contains(&notifier::CONSUMER_GROUP));
        assert!(!plain.contains(&search_indexer::CONSUMER_GROUP));
        assert!(!plain.contains(&decision::CONSUMER_GROUP));
        assert!(plain.contains(&automations::CONSUMER_GROUP));
        assert!(plain.contains(&csat::CONSUMER_GROUP));
        assert!(plain.contains(&project_billing::CONSUMER_GROUP));
        assert!(plain.contains(&webhook_out::CONSUMER_GROUP));
        assert!(plain.contains(&workflow::CONSUMER_GROUP));

        let full = consumer_groups_for(&config_with(&[
            ("MARULA_INTERNAL_TOKEN", "token"),
            (
                "MARULA_DECISION_BOT_USER_ID",
                "6d657269-6469-616e-0000-000000000001",
            ),
        ]));
        assert_eq!(full.len(), 8);
        assert!(full.contains(&search_indexer::CONSUMER_GROUP));
        assert!(full.contains(&decision::CONSUMER_GROUP));
    }

    #[tokio::test]
    async fn startup_gates_return_immediately_for_an_empty_list_or_pending_shutdown(
    ) -> Result<(), sqlx::Error> {
        let (_tx, shutdown) = watch::channel(false);
        assert!(wait_for_consumer_groups("redis://127.0.0.1:1", &[], shutdown).await);

        let (_tx, shutdown) = watch::channel(true);
        assert!(!wait_for_consumer_groups("redis://127.0.0.1:1", &["notifier"], shutdown).await);

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://lazy:lazy@127.0.0.1:1/lazy")?;
        let (_tx, shutdown) = watch::channel(true);
        assert_eq!(
            wait_for_restore_reconcile(&pool, "redis://127.0.0.1:1", 7, None, shutdown)
                .await
                .ok(),
            Some(false)
        );
        Ok(())
    }

    #[tokio::test]
    async fn startup_gate_observes_shutdown_during_an_unfinished_attempt() {
        let (tx, mut shutdown) = watch::channel(false);
        let gate = tokio::spawn(async move {
            during_shutdown(&mut shutdown, std::future::pending::<()>())
                .await
                .is_some()
        });
        tokio::task::yield_now().await;
        let _ = tx.send(true);
        assert!(matches!(gate.await, Ok(false)));
    }
}
