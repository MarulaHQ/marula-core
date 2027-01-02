//! worker/workflow — the multi-step workflow executor (the private build tracker Wave 43
//! lane 15, `p43-workflow-executor`).
//!
//! Purpose: run a declarative workflow document step by step, and NEVER
//! block a worker. The document model, its author-time validation and the
//! DAG walk live in `core_domain::workflow_document` (pure); THIS module is
//! the executor around it: it consumes the event stream for triggers and
//! for parked-run wakes, drives the walk, records every step on lane 14's
//! ledger, executes registry nodes through core-api's ORG-SCOPED seam, and
//! parks a run as a queued job rather than holding a connection.
//!
//! # The envelope-cursor model
//!
//! Like `automations.rs` and `webhook_out.rs`, this is a durable stream
//! consumer: it reads the domain-event stream under its own consumer group,
//! matches each envelope, and only ACKs after the work is durably queued.
//! Unlike them, the unit of work is a RUN: an event either STARTS a run (a
//! rule matched) or WAKES a parked one (a `flow.waitFor` matched). Both
//! become one `workflow.resume` job so the queue owns retry and dead-letter.
//!
//! # Parking is the engine change (spec item C2)
//!
//! `flow.delay`, `flow.waitUntil`, `flow.deadline`, `flow.waitFor`,
//! `flow.waitForAll` and `flow.awaitApproval` all PARK the run. The run's
//! cursor is written to `workflow_runs.resume_cursor` and the wake is a
//! `workflow.resume` job enqueued with the right `run_after` (the THREE
//! traps the spec names: `queue_runner::settle_job` learns this kind; the
//! wake is a QUEUE job, not `schedule_retry`; and the event router gains a
//! waiters index — `idx_workflow_runs_waiters`, read by
//! [`wake_matches`]).
//!
//! # The run is the author's
//!
//! Every node effect crosses to core-api as the run's AUTHOR
//! (`trigger_user_id`); the executor refuses a document with no author
//! rather than run it as a system user with more power (spec item B).
//!
//! Non-purpose: no document validation (core-domain refuses it), no ledger
//! SQL (lane 14), no domain writes here (effects flow through core-api).

use crate::consumer::{self, ConsumerSpec, Delivery, EntryHandler, EntryOutcome, PgLedger};
use crate::effects::{EffectApi, EffectOutcome};
use core_db::queue::{ClaimedJob, NewJob};
use core_db::workflow_runs as runs_db;
use core_db::workflow_runs::NewStep;
use core_domain::automations::AutomationSubjectKind;
use core_domain::entities::{Actor, AuditEvent};
use core_domain::node_registry::ParamRef;
use core_domain::node_registry::{self, ExecutorPath};
use core_domain::policy::Permission;
use core_domain::workflow_approvals::{self, GateRequest};
use core_domain::workflow_document::{
    self, EdgeOutcome, ForeachResume, OrgNodePolicy, WorkflowCursor, WorkflowDocError,
    WorkflowDocument, WorkflowNode, DEFAULT_FALSE_LABEL, DEFAULT_TRUE_LABEL, ERROR_LABEL,
    FLOW_ABANDON, FLOW_AWAIT_APPROVAL, FLOW_BRANCH, FLOW_DEADLINE, FLOW_DELAY, FLOW_FAIL,
    FLOW_FOREACH, FLOW_JOIN, FLOW_PARALLEL, FLOW_STOP, FLOW_SWITCH, FLOW_WAIT_FOR,
    FLOW_WAIT_FOR_ALL, FLOW_WAIT_UNTIL, HUMAN_TASK,
};
use core_domain::workflow_runs::{RunStatus, RunTrigger, StepStatus, WORKFLOW_RESUME_JOB};
use core_domain::workflow_subjects;
use core_domain::workflow_subjects::WorkflowTriggerFilter;
use core_domain::workflow_tasks::{
    self, AssigneeKind, FormField, FormFieldKind, HumanTaskSpec, TaskStatus,
};
use core_events::Envelope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Connection, PgPool};
use std::collections::BTreeMap;
use tokio::sync::watch;

pub(crate) const CONSUMER_GROUP: &str = "workflows";
const COUNT: usize = 50;
const SPEC: ConsumerSpec = ConsumerSpec::new(CONSUMER_GROUP, COUNT);

/// The core-api internal endpoint that executes ONE registry node
/// org-scoped, as the run's author.
pub const NODE_ENDPOINT: &str = "/api/internal/workflow/node";

/// A resume job's attempts come from the queue's retry policy
/// (`crate::queue_runner::queue_max_attempts`): a run that cannot move is
/// visible, not silently stuck, and the number is the same one every other
/// queued job gets.
///
/// How a `workflow.resume` job settled. The queue runner maps these 1:1
/// onto done / retry / dead so the executor owns its own classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOutcome {
    Done,
    Retry,
    Dead,
}

/// The executor's answer to one `workflow.resume` job.
#[derive(Debug, Clone)]
pub struct JobResult {
    pub outcome: JobOutcome,
    /// The reason recorded when the outcome is Retry or Dead.
    pub error: String,
}

impl JobResult {
    fn done() -> Self {
        Self {
            outcome: JobOutcome::Done,
            error: String::new(),
        }
    }
    fn retry(error: impl Into<String>) -> Self {
        Self {
            outcome: JobOutcome::Retry,
            error: error.into(),
        }
    }
    fn dead(error: impl Into<String>) -> Self {
        Self {
            outcome: JobOutcome::Dead,
            error: error.into(),
        }
    }
}

/// The immutable facts one run carries through its walk.
struct RunContext {
    org_id: uuid::Uuid,
    run_id: uuid::Uuid,
    /// Stable identity of the queue job executing this invocation. A queue
    /// replay reuses it, so a completed paid AI call is recovered by request
    /// id instead of being bought twice.
    call_scope: String,
    rule_id: Option<uuid::Uuid>,
    /// The author the run executes as (spec item B).
    actor_user_id: uuid::Uuid,
    /// The triggering envelope's PAYLOAD (Wave 43 lane 20, item A) — the
    /// same value core-api resolves a ticket from (`context.event.ticket_id`).
    /// It used to carry the whole envelope, which is why a ticket-writing
    /// node with no explicit `ticketId` refused: the payload was one level
    /// down. `event_type` and `event_entity` ride separately so the parking
    /// nodes and the condition scope still see them.
    event: Value,
    /// The triggering event's type (`ticket.created`, …), when an event
    /// started or woke this run.
    event_type: Option<String>,
    /// The triggering event's entity name (`ticket`, `client`, …), so a
    /// condition may name a subject field (`ticket.priority`).
    event_entity: Option<String>,
    /// The member who started a manual run; for event/schedule starts this
    /// is the workflow owner. `actor_user_id` stays the owner whose
    /// authority every node re-checks.
    starter_user_id: Option<uuid::Uuid>,
    subject_kind: Option<AutomationSubjectKind>,
    subject_id: Option<uuid::Uuid>,
    /// The minimal subject snapshot exposed as `subject.<path>`.
    subject: Value,
    subject_owner_id: Option<uuid::Uuid>,
    /// Manual/schedule typed inputs, carried across resumes.
    inputs: BTreeMap<String, Value>,
}

// ---------------------------------------------------------------------------
// The stream consumer: triggers and parked-run wakes
// ---------------------------------------------------------------------------

/// Runs the workflow stream consumer until shutdown. The harness owns the
/// group, the per-replica name, recovery, claiming, the live retry and the
/// dead-letter queue; this module decides which runs a trigger starts or wakes.
pub async fn run_workflow_stream(pool: PgPool, redis_url: String, shutdown: watch::Receiver<bool>) {
    let handler = WorkflowHandler { pool: pool.clone() };
    let ledger = PgLedger::new(pool);
    let mut shutdown = shutdown;
    consumer::run(
        &redis_url,
        &SPEC,
        consumer::consumer_name(CONSUMER_GROUP),
        &ledger,
        &handler,
        &mut shutdown,
    )
    .await;
}

struct WorkflowHandler {
    pool: PgPool,
}

impl EntryHandler for WorkflowHandler {
    async fn handle(&self, batch: &[Delivery]) -> Vec<EntryOutcome> {
        let mut outcomes = Vec::with_capacity(batch.len());
        for delivery in batch {
            outcomes.push(match match_envelope(&self.pool, &delivery.envelope).await {
                Ok(()) => EntryOutcome::Settled,
                Err(error) => EntryOutcome::Retry(format!("workflow match failed: {error}")),
            });
        }
        outcomes
    }
}

/// Starts runs for every enabled workflow document listening for this
/// event type, and wakes every parked run waiting on it.
async fn match_envelope(pool: &PgPool, envelope: &Envelope) -> anyhow::Result<()> {
    // Engine lifecycle events (workflow.started, workflow.simulated, task
    // and schedule events) are recorded for audit and the event stream, but
    // must never start another workflow or wake a waiter: a workflow that
    // started on them could recursively trigger itself forever.
    if core_domain::events::is_engine_lifecycle_event(&envelope.event_type) {
        return Ok(());
    }
    // The PAYLOAD rides the job as `event`: it is the value a node reads a
    // ticket from (`context.event.ticket_id`) and the subject a condition
    // reads a field from. The type and entity ride beside it — the whole
    // envelope used to be `event`, which is the disagreement item A fixed.
    let event = envelope.payload.clone();
    let mut tx = pool.begin().await?;

    // (1) START: enabled workflow documents whose trigger is this event.
    let rules = core_db::automations::list_enabled_workflows_by_trigger(
        &mut *tx,
        envelope.org_id,
        &envelope.event_type,
    )
    .await?;
    for rule in rules {
        let kind = rule.subject_kind;
        let filter = match WorkflowTriggerFilter::from_value(Some(&rule.trigger_filter)) {
            Ok(filter) => filter,
            Err(error) => {
                tracing::warn!(rule_id = %rule.id, %error, "workflow trigger_filter invalid; rule skipped");
                continue;
            }
        };
        // Subject-scoped matching: a subject that needs an id fires only when
        // this envelope identifies one of its kind; organization-wide rules
        // match every event their trigger names. The closed filter then
        // narrows by board/client/exact payload fields.
        if kind != AutomationSubjectKind::Organization
            && workflow_subjects::event_subject_id(kind, &event).is_none()
        {
            continue;
        }
        if !filter.matches(kind, &event) {
            continue;
        }
        let subject_id = workflow_subjects::event_subject_id(kind, &event);
        let payload = json!({
            "op": "start",
            "rule_id": rule.id,
            "trigger_event_id": envelope.id,
            "event": event.clone(),
            "event_type": envelope.event_type,
            "event_entity": envelope.entity,
            "trigger_kind": "event",
            "subject_kind": kind.as_str(),
            "subject_id": subject_id,
            "inputs": {},
        });
        if let Err(error) = enqueue_resume(
            &mut *tx,
            envelope.org_id,
            payload,
            &format!("{WORKFLOW_RESUME_JOB}:start:{}:{}", rule.id, envelope.id),
        )
        .await
        {
            tracing::error!(%error, rule_id = %rule.id, "workflow start enqueue failed; leaving unacked");
            return Err(error.into());
        }
    }

    // (2) WAKE: parked runs waiting on this event type (the waiters index).
    let waiting =
        runs_db::list_waiting_on_event(&mut tx, envelope.org_id, &envelope.event_type).await?;
    for run in waiting {
        let payload = json!({
            "op": "resume",
            "run_id": run.id,
            "event": event.clone(),
            "event_type": envelope.event_type,
            "event_entity": envelope.entity,
        });
        if let Err(error) = enqueue_resume(
            &mut *tx,
            envelope.org_id,
            payload,
            &format!("{WORKFLOW_RESUME_JOB}:resume:{}:{}", run.id, envelope.id),
        )
        .await
        {
            tracing::error!(%error, run_id = %run.id, "workflow resume enqueue failed; leaving unacked");
            return Err(error.into());
        }
    }

    tx.commit().await?;
    Ok(())
}

/// Enqueues one `workflow.resume` job inside the caller's transaction, so
/// the trigger/wake and the job that runs it are one durable fact.
///
/// Dedupe-keyed on the run (or rule) and the event. The stream is
/// at-least-once: an entry replayed after a crash, or claimed from a consumer
/// that died mid-handling, is read again, and a second resume job for the same
/// pair would start or resume the same run twice. `Ok(None)` therefore is a
/// settled entry — the job exists, in whatever state.
async fn enqueue_resume<'e, E>(
    executor: E,
    org_id: uuid::Uuid,
    payload: Value,
    dedupe_key: &str,
) -> core_db::DbResult<Option<uuid::Uuid>>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    core_db::queue::enqueue_deduped(
        executor,
        &NewJob {
            org_id,
            kind: WORKFLOW_RESUME_JOB.to_string(),
            payload,
            max_attempts: crate::queue_runner::queue_max_attempts(),
        },
        dedupe_key,
    )
    .await
}

// ---------------------------------------------------------------------------
// The resume job: start a run, or continue a parked one
// ---------------------------------------------------------------------------

/// Executes one `workflow.resume` job. Called in-process by the queue
/// runner (like `webhook.deliver`), so the executor never leaves the worker
/// and node effects still cross the org-scoped seam.
pub async fn process_resume_job<E: EffectApi>(
    pool: &PgPool,
    effects: &E,
    job: &ClaimedJob,
) -> JobResult {
    let op = job.payload.get("op").and_then(Value::as_str).unwrap_or("");
    let event = job.payload.get("event").cloned().unwrap_or(Value::Null);
    match op {
        "start" => process_start(pool, effects, job, event).await,
        "resume" => process_resume(pool, effects, job, event).await,
        other => JobResult::dead(format!(
            "malformed workflow.resume payload: unknown op {other:?}"
        )),
    }
}

async fn process_start<E: EffectApi>(
    pool: &PgPool,
    effects: &E,
    job: &ClaimedJob,
    event: Value,
) -> JobResult {
    let Some(rule_id) = job
        .payload
        .get("rule_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
    else {
        return JobResult::dead("malformed start payload: rule_id missing");
    };
    let trigger_event_id = job
        .payload
        .get("trigger_event_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok());

    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(error) => return JobResult::retry(format!("db acquire failed: {error}")),
    };
    let rule = match core_db::automations::get_workflow(&mut *conn, job.org_id, rule_id).await {
        Ok(rule) => rule,
        Err(core_db::DbError::NotFound) => {
            return JobResult::dead("workflow rule missing or not a workflow document")
        }
        Err(error) => return JobResult::retry(format!("workflow rule lookup failed: {error}")),
    };
    if rule.archived_at.is_some() {
        return JobResult::dead("archived workflow cannot start");
    }
    // A workflow runs as its owner/author; no owner means no safe principal.
    let Some(owner) = rule.created_by else {
        return JobResult::dead("workflow has no owner; refusing to run as a system user");
    };
    // Validate the document before a single step runs.
    let doc = match WorkflowDocument::parse(&rule.definition) {
        Ok(doc) => doc,
        Err(error) => return JobResult::dead(format!("invalid workflow document: {error}")),
    };
    let trigger_kind = job
        .payload
        .get("trigger_kind")
        .and_then(Value::as_str)
        .unwrap_or("event");
    let trigger = match trigger_kind {
        "manual" => RunTrigger::Manual,
        "schedule" => RunTrigger::Schedule,
        _ => RunTrigger::Event,
    };
    let schedule_id = job
        .payload
        .get("schedule_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok());
    let schedule_slot = job
        .payload
        .get("schedule_slot")
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));
    // `trigger.schedule` is wired to a real schedule row: a scheduled start
    // with no valid, enabled schedule for this workflow is refused rather
    // than running an orphaned wake.
    if trigger == RunTrigger::Schedule {
        let workflow_doc = match core_db::automations::get_workflow_document(
            &mut *conn, job.org_id, rule_id,
        )
        .await
        {
            Ok(doc) => doc,
            Err(core_db::DbError::NotFound) => {
                return JobResult::dead("scheduled start refused: workflow missing")
            }
            Err(error) => {
                return JobResult::retry(format!("workflow lookup failed: {error}"));
            }
        };
        if workflow_doc.trigger_event != core_domain::workflow_schedules::WORKFLOW_SCHEDULE_TRIGGER
        {
            return JobResult::dead(
                "scheduled start refused: workflow trigger_event is not trigger.schedule",
            );
        }
        let Some(schedule_id) = schedule_id else {
            return JobResult::dead("scheduled start refused: schedule_id missing");
        };
        match core_db::workflow_schedules::get(&mut conn, job.org_id, schedule_id).await {
            Ok(schedule) if schedule.workflow_id == rule.id && schedule.enabled => {}
            Ok(_) => {
                return JobResult::dead(
                    "scheduled start refused: schedule is disabled or belongs to another workflow",
                )
            }
            Err(core_db::DbError::NotFound) => {
                return JobResult::dead(
                    "scheduled start refused: schedule does not exist in this org",
                )
            }
            Err(error) => return JobResult::retry(format!("schedule lookup failed: {error}")),
        }
    }
    let subject_kind = job
        .payload
        .get("subject_kind")
        .and_then(Value::as_str)
        .and_then(AutomationSubjectKind::parse)
        .unwrap_or(rule.subject_kind);
    let subject_id = job
        .payload
        .get("subject_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .or_else(|| workflow_subjects::event_subject_id(subject_kind, &event));
    if subject_kind != AutomationSubjectKind::Organization
        && subject_id.is_none()
        && trigger != RunTrigger::Event
    {
        return JobResult::dead("manual/scheduled run has no subject id");
    }
    // Resolve the subject snapshot. Manual and schedule starts were
    // validated by the API/sweep, so a vanished record is a dead job; an
    // event start falls back to the envelope payload (the record may have
    // been deleted after the event was published).
    let resolved_subject = match (
        subject_kind != AutomationSubjectKind::Organization,
        subject_id,
    ) {
        (false, _) | (true, None) => {
            core_db::workflow_subjects::resolve_subject(&mut conn, job.org_id, subject_kind, None)
                .await
                .ok()
        }
        (true, Some(id)) => match core_db::workflow_subjects::resolve_subject(
            &mut conn,
            job.org_id,
            subject_kind,
            Some(id),
        )
        .await
        {
            Ok(subject) => Some(subject),
            Err(core_db::DbError::NotFound) if trigger == RunTrigger::Event => None,
            Err(core_db::DbError::NotFound) => {
                return JobResult::dead("workflow subject is missing")
            }
            Err(error) => {
                return JobResult::retry(format!("workflow subject lookup failed: {error}"));
            }
        },
    };
    let subject_snapshot = resolved_subject
        .as_ref()
        .map(|s| s.snapshot.clone())
        .unwrap_or_else(|| {
            let mut obj = event.as_object().cloned().unwrap_or_default();
            if let Some(id) = subject_id {
                obj.insert("id".into(), json!(id));
                obj.insert(subject_kind.as_str().to_string(), json!(id));
            }
            Value::Object(obj)
        });
    let subject_owner_id = resolved_subject.as_ref().and_then(|s| s.owner_user_id);
    let raw_inputs = job
        .payload
        .get("inputs")
        .cloned()
        .unwrap_or_else(|| json!({}));
    // Event starts carry `{}`; apply declared defaults and reject malformed
    // inputs identically to the manual API so `inputs.<key>` never sees a
    // missing default.
    let inputs =
        match core_domain::workflow_subjects::validate_inputs(&doc.inputs, Some(&raw_inputs)) {
            Ok(values) => values,
            Err(error) => {
                return JobResult::dead(format!("workflow inputs do not validate: {error}"));
            }
        };
    let inputs_val = Value::Object(inputs.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    let starter = job
        .payload
        .get("starter_user_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .or(Some(owner));
    // Duplicate-start policy: refuse_active serialises starts for the same
    // workflow + subject (including organization-wide runs) with a
    // transaction-scoped advisory lock, re-checks the ledger and inserts under
    // the lock. A concurrent start is suppressed with an audit row. A retry of
    // THIS job recovers the run it already inserted instead of suppressing it
    // or minting a new run.
    let duplicate_lock_key = if doc.refuses_duplicate_active() {
        let subject_key = subject_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "organization".to_string());
        Some(format!(
            "workflow-active:{}:{}:{}:{}",
            job.org_id,
            rule.id,
            subject_kind.as_str(),
            subject_key
        ))
    } else {
        None
    };
    let start_cursor = serde_json::to_value(WorkflowCursor::start()).unwrap_or(Value::Null);
    let mut start_tx = match conn.begin().await {
        Ok(tx) => tx,
        Err(error) => return JobResult::retry(format!("start transaction failed: {error}")),
    };
    match runs_db::get_run_for_trigger_job(&mut start_tx, job.org_id, job.id).await {
        Ok(Some(existing)) => {
            let status = existing.status;
            drop(start_tx);
            if status == RunStatus::Running {
                drop(conn);
                return recover_continuation(
                    pool,
                    effects,
                    job,
                    event,
                    existing,
                    Some(start_cursor),
                )
                .await;
            }
            return JobResult::done();
        }
        Ok(None) => {}
        Err(error) => return JobResult::retry(format!("start job run lookup failed: {error}")),
    }
    if let Some(key) = duplicate_lock_key.as_deref() {
        if let Err(error) = sqlx::query!("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)", key)
            .execute(&mut *start_tx)
            .await
        {
            return JobResult::retry(format!("duplicate-start lock failed: {error}"));
        }
        let active = runs_db::has_active_for_subject(
            &mut start_tx,
            job.org_id,
            rule.id,
            subject_kind.as_str(),
            subject_id,
        )
        .await;
        match active {
            Ok(true) => {
                let _ = core_db::audit::insert(
                    &mut *start_tx,
                    &core_domain::entities::AuditEvent {
                        id: uuid::Uuid::now_v7(),
                        org_id: job.org_id,
                        actor: core_domain::entities::Actor::System,
                        action: "workflow.duplicate_start_suppressed".into(),
                        entity_type: Some("workflow_run".into()),
                        entity_id: subject_id.map(|id| id.to_string()),
                        detail: json!({
                            "rule_id": rule.id,
                            "subject_kind": subject_kind.as_str(),
                            "subject_id": subject_id,
                            "trigger": trigger.as_str(),
                        }),
                        ip: None,
                        occurred_at: chrono::Utc::now(),
                    },
                )
                .await;
                let _ = start_tx.commit().await;
                return JobResult::done();
            }
            Ok(false) => {}
            Err(error) => {
                return JobResult::retry(format!("duplicate-start check failed: {error}"));
            }
        }
    }
    let run_result = runs_db::insert_run(
        &mut start_tx,
        job.org_id,
        &runs_db::NewRun {
            rule_id: Some(rule.id),
            rule_name: rule.name.clone(),
            rule_version: rule.revision,
            rule_definition: rule.definition.clone(),
            catalogue_version: node_registry::CATALOGUE_VERSION.to_string(),
            trigger,
            trigger_event_id,
            trigger_job_id: Some(job.id),
            trigger_user_id: starter,
            owner_user_id: Some(owner),
            subject_kind: Some(subject_kind.as_str().to_string()),
            subject_id,
            inputs: inputs_val.clone(),
            schedule_id,
            schedule_slot,
            resumed_from: None,
            resume_cursor: Some(start_cursor),
        },
        RunStatus::Running,
    )
    .await;
    let run = match run_result {
        Ok(run) => match start_tx.commit().await {
            Ok(()) => run,
            Err(error) => return JobResult::retry(format!("start commit failed: {error}")),
        },
        Err(error) => return JobResult::retry(format!("insert_run failed: {error}")),
    };
    if let (Some(schedule_id), Some(slot)) = (schedule_id, schedule_slot) {
        let _ = core_db::workflow_schedules::attach_run_to_slot(
            &mut conn,
            job.org_id,
            schedule_id,
            slot,
            run.id,
        )
        .await;
    }
    let _ = emit_worker_event(
        &mut conn,
        job.org_id,
        core_domain::events::types::WORKFLOW_STARTED,
        "workflow_run",
        Some(&run.id.to_string()),
        &json!({
            "run_id": run.id,
            "workflow_id": rule.id,
            "trigger": trigger.as_str(),
            "subject_kind": subject_kind.as_str(),
            "subject_id": subject_id,
        }),
    )
    .await;
    let mut cursor = WorkflowCursor::start();
    cursor.inputs = inputs.clone();
    let ctx = RunContext {
        org_id: job.org_id,
        run_id: run.id,
        call_scope: job.id.to_string(),
        rule_id: Some(rule.id),
        actor_user_id: owner,
        event,
        event_type: job
            .payload
            .get("event_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        event_entity: job
            .payload
            .get("event_entity")
            .and_then(Value::as_str)
            .map(str::to_string),
        starter_user_id: starter,
        subject_kind: Some(subject_kind),
        subject_id,
        subject: subject_snapshot,
        subject_owner_id,
        inputs,
    };
    // Wave 56: the graph is re-checked as it stands now, before a single step
    // runs. A published document whose author has since lost the authority it
    // exercises is refused here, with the refusal on the audit trail.
    match authority_gate(&mut conn, job.org_id, owner, &doc).await {
        Ok(None) => execute_run(pool, effects, &ctx, &doc, cursor).await,
        Ok(Some(refusal)) => {
            refuse_run(
                &mut conn,
                job.org_id,
                run.id,
                Some(rule.id),
                owner,
                &refusal,
            )
            .await
        }
        Err(error) => JobResult::retry(format!("authority re-check failed: {error}")),
    }
}

/// Emits one event on the transactional outbox from a worker connection.
/// The worker holds an autocommit connection in the executor, so each
/// event opens its own short transaction using the same outbox writer.
async fn emit_worker_event(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
    event_type: &str,
    entity: &str,
    entity_id: Option<&str>,
    payload: &Value,
) -> Result<(), String> {
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| format!("outbox begin failed: {e}"))?;
    core_db::outbox::insert(
        &mut tx,
        uuid::Uuid::now_v7(),
        org_id,
        event_type,
        entity,
        entity_id,
        payload,
    )
    .await
    .map_err(|e| format!("outbox insert failed: {e}"))?;
    tx.commit()
        .await
        .map_err(|e| format!("outbox commit failed: {e}"))
}

async fn process_resume<E: EffectApi>(
    pool: &PgPool,
    effects: &E,
    job: &ClaimedJob,
    event: Value,
) -> JobResult {
    let Some(parent_id) = job
        .payload
        .get("run_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
    else {
        return JobResult::dead("malformed resume payload: run_id missing");
    };
    // The lock + child check + continuation insert must be one transaction,
    // so two concurrent wakes cannot both create a continuation.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(error) => return JobResult::retry(format!("db begin failed: {error}")),
    };
    let parent = match runs_db::get_run(&mut tx, job.org_id, parent_id).await {
        Ok(run) => run,
        Err(core_db::DbError::NotFound) => return JobResult::dead("parked run missing"),
        Err(error) => return JobResult::retry(format!("run lookup failed: {error}")),
    };
    if parent.status == RunStatus::Running {
        // A task completion can race the run's own park (the task row commits
        // before the run becomes waiting). Retry the wake instead of settling
        // this job as a no-op.
        return JobResult::retry("run is still running; retry the wake");
    }
    if parent.status != RunStatus::Waiting {
        // Already resumed by another wake or terminal: nothing to do.
        return JobResult::done();
    }
    // A replayed wake whose earlier attempt already created the continuation:
    // a still-running child is recovered from its durable cursor; a parked or
    // terminal child (or another job's child) is already handled.
    let existing_child =
        match runs_db::continuation_for_job(&mut tx, job.org_id, parent_id, job.id).await {
            Ok(child) => child,
            Err(error) => return JobResult::retry(format!("continuation lookup failed: {error}")),
        };
    if let Some(child) = existing_child {
        if child.status == RunStatus::Running {
            let fallback = parent.resume_cursor.clone();
            drop(tx);
            return recover_continuation(pool, effects, job, event, child, fallback).await;
        }
        return JobResult::done();
    }
    let owner = if parent.owner_recorded {
        parent.owner_user_id
    } else {
        parent.owner_user_id.or(parent.trigger_user_id)
    };
    let Some(author) = owner else {
        return JobResult::dead("parked run has no owner; refusing to resume as a system user");
    };
    // The document and the continuation state ride the PARENT: `begin_resumed`
    // copies both onto the continuation, so reading them here is reading the
    // same values — and it has to happen before the continuation exists,
    // because a gate's decision is judged BEFORE the run is continued.
    let doc = match WorkflowDocument::parse(&parent.rule_definition) {
        Ok(doc) => doc,
        Err(error) => return JobResult::dead(format!("invalid workflow document: {error}")),
    };
    let mut cursor: WorkflowCursor = parent
        .resume_cursor
        .clone()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    // A gate's continuation is earned by its OWN approving decision. A wake
    // that does not satisfy the gate is recorded against the run and the run
    // stays parked: no continuation row exists for a decision that did not
    // release it.
    let event_type = job.payload.get("event_type").and_then(Value::as_str);
    // Wave 56: the authority re-check runs on every RESUME too, before a
    // continuation exists. A permission change while the run was parked must
    // not let the rest of the graph run on authority nobody holds now.
    match authority_gate(&mut tx, job.org_id, author, &doc).await {
        Ok(None) => {}
        Ok(Some(refusal)) => {
            let result = refuse_run(
                &mut tx,
                job.org_id,
                parent_id,
                parent.rule_id,
                author,
                &refusal,
            )
            .await;
            if matches!(result.outcome, JobOutcome::Retry) {
                return result;
            }
            if let Err(error) = tx.commit().await {
                return JobResult::retry(format!("authority refusal commit failed: {error}"));
            }
            return result;
        }
        Err(error) => return JobResult::retry(format!("authority re-check failed: {error}")),
    }
    // The decision's own fields (proposal id, entity, deciding principal) ride
    // the wake EVENT; the job payload only carries the op, the run and the
    // event's type beside it. Reading the payload here asked every decision for
    // a `proposal_id` it never carries, so every gate wake refused itself as
    // `approval_unbound` and no gate could be released.
    match gate_verdict(
        &mut tx, job.org_id, parent_id, &cursor, &doc, &event, event_type,
    )
    .await
    {
        Ok(None) => {}
        Ok(Some(refusal)) => {
            if refusal.record {
                if let Err(error) = record_gate_refusal(
                    &mut tx, job.org_id, parent_id, &cursor, &refusal, event_type,
                )
                .await
                {
                    return JobResult::retry(format!("gate refusal write failed: {error}"));
                }
            }
            if let Err(error) = tx.commit().await {
                return JobResult::retry(format!("gate refusal commit failed: {error}"));
            }
            tracing::warn!(
                run_id = %parent_id,
                code = refusal.code,
                detail = %refusal.detail,
                "workflow approval refused; the run stays parked"
            );
            return JobResult::done();
        }
        Err(error) => return JobResult::retry(format!("gate verdict failed: {error}")),
    }
    // The continuation is a NEW row; the parked row is never rewritten.
    let run = match runs_db::begin_resumed(&mut tx, job.org_id, parent_id, Some(job.id)).await {
        Ok(run) => run,
        Err(core_db::DbError::Conflict(_)) => {
            // A competing wake may have created the child between our lookup
            // and the locked insert. Only the same job may recover a still
            // running child; any other child stays the duplicate-wake guard.
            let existing =
                match runs_db::continuation_for_job(&mut tx, job.org_id, parent_id, job.id).await {
                    Ok(child) => child,
                    Err(error) => {
                        return JobResult::retry(format!("continuation lookup failed: {error}"))
                    }
                };
            if let Some(child) = existing {
                if child.status == RunStatus::Running {
                    let fallback = parent.resume_cursor.clone();
                    drop(tx);
                    return recover_continuation(pool, effects, job, event, child, fallback).await;
                }
            }
            return JobResult::done();
        }
        Err(error) => return JobResult::retry(format!("begin_resumed failed: {error}")),
    };
    // Loop protection: a resumed run may not re-enter past the document's
    // bound (spec item D). Persist the incremented cursor before commit so a
    // replay recovers the continuation at this depth.
    let over_depth = cursor.depth >= doc.loop_max_depth;
    if !over_depth {
        cursor.depth += 1;
        if let Err(error) = checkpoint_cursor(&mut tx, job.org_id, run.id, &cursor).await {
            return JobResult::retry(error);
        }
    }
    if let Err(error) = tx.commit().await {
        return JobResult::retry(format!("begin_resumed commit failed: {error}"));
    }
    if over_depth {
        if let Ok(mut conn) = pool.acquire().await {
            let _ = runs_db::finish_run(
                &mut conn,
                job.org_id,
                run.id,
                RunStatus::Failed,
                Some("loop_max_depth"),
                Some("resumed past the document's loop.maxDepth"),
            )
            .await;
        }
        return JobResult::done();
    }
    let subject_kind = parent
        .subject_kind
        .as_deref()
        .and_then(AutomationSubjectKind::parse);
    let subject_id = parent.subject_id;
    let resolved_subject = match (subject_kind, subject_id) {
        (Some(kind), id) => match pool.acquire().await {
            Ok(mut subject_conn) => {
                core_db::workflow_subjects::resolve_subject(&mut subject_conn, job.org_id, kind, id)
                    .await
                    .ok()
            }
            Err(_) => None,
        },
        _ => None,
    };
    let subject_snapshot = resolved_subject
        .as_ref()
        .map(|s| s.snapshot.clone())
        .unwrap_or_else(|| {
            let mut obj = event.as_object().cloned().unwrap_or_default();
            if let (Some(kind), Some(id)) = (subject_kind, subject_id) {
                obj.insert("id".into(), json!(id));
                obj.insert(kind.as_str().to_string(), json!(id));
            }
            Value::Object(obj)
        });
    let subject_owner_id = resolved_subject.as_ref().and_then(|s| s.owner_user_id);
    let inputs: BTreeMap<String, Value> = parent
        .inputs
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    cursor.inputs = inputs.clone();
    let ctx = RunContext {
        org_id: job.org_id,
        run_id: run.id,
        call_scope: job.id.to_string(),
        rule_id: parent.rule_id,
        actor_user_id: author,
        event,
        event_type: job
            .payload
            .get("event_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        event_entity: job
            .payload
            .get("event_entity")
            .and_then(Value::as_str)
            .map(str::to_string),
        starter_user_id: parent.trigger_user_id,
        subject_kind,
        subject_id,
        subject: subject_snapshot,
        subject_owner_id,
        inputs,
    };
    execute_run(pool, effects, &ctx, &doc, cursor).await
}

/// Continues an existing running continuation when its wake job is replayed
/// after a crash. The cursor checkpoint on the child row carries durable
/// execution progress; a competing wake's child is never recovered here.
async fn recover_continuation<E: EffectApi>(
    pool: &PgPool,
    effects: &E,
    job: &ClaimedJob,
    event: Value,
    child: core_db::workflow_runs::RunRow,
    fallback_cursor: Option<Value>,
) -> JobResult {
    let doc = match WorkflowDocument::parse(&child.rule_definition) {
        Ok(doc) => doc,
        Err(error) => return JobResult::dead(format!("invalid workflow document: {error}")),
    };
    let owner = if child.owner_recorded {
        child.owner_user_id
    } else {
        child.owner_user_id.or(child.trigger_user_id)
    };
    let Some(author) = owner else {
        return JobResult::dead("parked run has no owner; refusing to resume as a system user");
    };
    {
        let mut conn = match pool.acquire().await {
            Ok(conn) => conn,
            Err(error) => return JobResult::retry(format!("db acquire failed: {error}")),
        };
        match authority_gate(&mut conn, job.org_id, author, &doc).await {
            Ok(None) => {}
            Ok(Some(refusal)) => {
                return refuse_run(
                    &mut conn,
                    job.org_id,
                    child.id,
                    child.rule_id,
                    author,
                    &refusal,
                )
                .await
            }
            Err(error) => return JobResult::retry(format!("authority re-check failed: {error}")),
        }
    }
    let cursor_value = match child.resume_cursor.clone().or(fallback_cursor) {
        Some(value) => value,
        None => return JobResult::retry("continuation has no durable cursor"),
    };
    let mut cursor: WorkflowCursor = match serde_json::from_value(cursor_value) {
        Ok(cursor) => cursor,
        Err(error) => return JobResult::dead(format!("continuation cursor invalid: {error}")),
    };
    let subject_kind = child
        .subject_kind
        .as_deref()
        .and_then(AutomationSubjectKind::parse);
    let subject_id = child.subject_id;
    let resolved_subject = match (subject_kind, subject_id) {
        (Some(kind), id) => match pool.acquire().await {
            Ok(mut subject_conn) => {
                core_db::workflow_subjects::resolve_subject(&mut subject_conn, job.org_id, kind, id)
                    .await
                    .ok()
            }
            Err(_) => None,
        },
        _ => None,
    };
    let subject_snapshot = resolved_subject
        .as_ref()
        .map(|s| s.snapshot.clone())
        .unwrap_or_else(|| {
            let mut obj = event.as_object().cloned().unwrap_or_default();
            if let (Some(kind), Some(id)) = (subject_kind, subject_id) {
                obj.insert("id".into(), json!(id));
                obj.insert(kind.as_str().to_string(), json!(id));
            }
            Value::Object(obj)
        });
    let subject_owner_id = resolved_subject.as_ref().and_then(|s| s.owner_user_id);
    let inputs: BTreeMap<String, Value> = child
        .inputs
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    cursor.inputs = inputs.clone();
    let ctx = RunContext {
        org_id: job.org_id,
        run_id: child.id,
        call_scope: job.id.to_string(),
        rule_id: child.rule_id,
        actor_user_id: author,
        event,
        event_type: job
            .payload
            .get("event_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        event_entity: job
            .payload
            .get("event_entity")
            .and_then(Value::as_str)
            .map(str::to_string),
        starter_user_id: child.trigger_user_id,
        subject_kind,
        subject_id,
        subject: subject_snapshot,
        subject_owner_id,
        inputs,
    };
    execute_run(pool, effects, &ctx, &doc, cursor).await
}

async fn checkpoint_cursor(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
    run_id: uuid::Uuid,
    cursor: &WorkflowCursor,
) -> Result<(), String> {
    let value = serde_json::to_value(cursor)
        .map_err(|error| format!("cursor serialize failed: {error}"))?;
    runs_db::checkpoint_run_cursor(conn, org_id, run_id, &value)
        .await
        .map_err(|error| format!("cursor checkpoint failed: {error}"))
}

// ---------------------------------------------------------------------------
// The approval gate: which decision releases the run, and from whom
// ---------------------------------------------------------------------------

/// A wake that arrived at a parked gate and did NOT satisfy it.
struct GateRefusal {
    /// Machine-readable reason, recorded with the run.
    code: &'static str,
    /// Prose an operator can act on.
    detail: String,
    /// The principal whose decision was refused, when the wake names one.
    actor: Option<uuid::Uuid>,
    /// The approval row the wake named, if it named one.
    proposal_id: Option<uuid::Uuid>,
    /// Whether this is worth an audit row. A decision on a non-gate proposal
    /// wakes every parked gate in the org (the waiters index matches the event
    /// TYPE, exactly as `flow.waitFor` does); it is refused silently, while a
    /// decision ABOUT a gate is recorded against the run it failed to release.
    record: bool,
}

/// Decides whether this wake releases the run parked at its gate.
///
/// `Ok(None)` covers two cases that both continue: the run is not parked at a
/// gate (every other parking node keeps its own rule), or the gate's own
/// approving decision arrived from a principal the gate entitles. `Ok(Some(_))`
/// is a decision that does not release the gate; the caller records it and
/// leaves the run parked.
///
/// `event` is the wake's event VALUE (the `event` field of the job payload,
/// what a publisher emitted), not the payload around it: the proposal id, the
/// entity and the deciding principal are fields of the event.
///
/// The event is not trusted for the decision itself. It names the row; the row
/// is the record, so the status, the decider and the gate binding are read from
/// it, and the decider is checked against the approvers the row carries — the
/// list the approver actually saw.
async fn gate_verdict(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
    run_id: uuid::Uuid,
    cursor: &WorkflowCursor,
    doc: &WorkflowDocument,
    event: &Value,
    event_type: Option<&str>,
) -> core_db::DbResult<Option<GateRefusal>> {
    let Some(gate_id) = cursor.parked_node.as_deref() else {
        return Ok(None);
    };
    let Some(node) = doc.node(gate_id) else {
        // An unknown parked node is the walk's failure to report, not ours.
        return Ok(None);
    };
    if node.node_type != FLOW_AWAIT_APPROVAL {
        // A `flow.waitFor` on the same event type is a plain wait.
        return Ok(None);
    }
    // No event: this is the expiry, and `parking_node` honours `onExpiry`.
    let Some(event_type) = event_type else {
        return Ok(None);
    };

    let proposal_id = event
        .get("proposal_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok());
    let actor = event
        .get(
            if event_type == core_domain::events::types::AGENT_PROPOSAL_DECLINED {
                "declined_by"
            } else {
                "approved_by"
            },
        )
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok());
    let about_a_gate = !matches!(
        event.get("entity").and_then(Value::as_str),
        Some(entity) if entity != workflow_approvals::GATE_ENTITY
    );
    let refuse = |code: &'static str, detail: String, record: bool| {
        Ok::<Option<GateRefusal>, core_db::DbError>(Some(GateRefusal {
            code,
            detail,
            actor,
            proposal_id,
            record,
        }))
    };

    if !about_a_gate {
        // Another kind of proposal's approval. It cannot release this gate,
        // and recording it would bury a run's real refusals under noise from
        // decisions about tickets.
        return refuse(
            "approval_other_proposal",
            "the decision is not a workflow approval".to_string(),
            false,
        );
    }
    let Some(bound) = cursor.approvals.get(gate_id) else {
        return refuse(
            "approval_unbound",
            format!("the run parked at {gate_id:?} with no approval bound to it"),
            true,
        );
    };
    let Ok(bound) = uuid::Uuid::parse_str(bound) else {
        return refuse(
            "approval_unbound",
            format!("the approval bound to {gate_id:?} is not a proposal id"),
            true,
        );
    };
    let Some(proposal_id) = proposal_id else {
        return refuse(
            "approval_unbound",
            "the decision names no approval row".to_string(),
            true,
        );
    };
    if proposal_id != bound {
        return refuse(
            "approval_other_gate",
            format!("a decision on {proposal_id} does not satisfy the gate bound to {bound}"),
            true,
        );
    }
    if event_type == core_domain::events::types::AGENT_PROPOSAL_DECLINED {
        // A veto. The row is decided once, so no later approval can release
        // this gate; the run waits out its expiry, which is the one resolution
        // the author had to declare.
        return refuse(
            "approval_declined",
            format!("approval {proposal_id} was declined, not approved"),
            true,
        );
    }
    if event_type != core_domain::events::types::AGENT_PROPOSAL_APPROVED {
        return refuse(
            "approval_unknown_event",
            format!("{event_type} cannot decide a gate"),
            true,
        );
    }

    let row = match core_db::agent_platform::get_proposal(&mut *conn, org_id, proposal_id).await {
        Ok(row) => row,
        Err(core_db::DbError::NotFound) => {
            return refuse(
                "approval_unknown",
                format!("no approval row {proposal_id} in this org"),
                true,
            )
        }
        Err(error) => return Err(error),
    };
    let request = GateRequest::from_row(&row.proposed_value);
    let bound_to_this_gate = row.entity == workflow_approvals::GATE_ENTITY
        && row.entity_id == Some(run_id)
        && request.as_ref().is_some_and(|gate| gate.gate == gate_id);
    if !bound_to_this_gate {
        return refuse(
            "approval_other_gate",
            format!("approval {proposal_id} gates another run or another node"),
            true,
        );
    }
    if row.status != "approved" {
        return refuse(
            "approval_not_approved",
            format!("approval {proposal_id} is {}, not approved", row.status),
            true,
        );
    }
    let Some(decided_by) = row.decided_by else {
        return refuse(
            "approval_not_approved",
            format!("approval {proposal_id} records no deciding principal"),
            true,
        );
    };
    if Some(decided_by) != actor {
        return refuse(
            "approval_decider_mismatch",
            format!("the decision names {actor:?} but the row was decided by {decided_by}"),
            true,
        );
    }
    let approvers = request.map(|gate| gate.approvers).unwrap_or_default();
    let roles = core_db::users::effective_roles_for_user(&mut *conn, decided_by, org_id).await?;
    let keys: Vec<String> = roles
        .iter()
        .filter_map(|role| role.builtin.map(|builtin| builtin.as_str().to_string()))
        .collect();
    let names: Vec<String> = roles.iter().map(|role| role.name.clone()).collect();
    if !workflow_approvals::entitled(&approvers, decided_by, &keys, &names) {
        return refuse(
            "approval_not_entitled",
            format!("{decided_by} is not one of this gate's approvers"),
            true,
        );
    }
    Ok(None)
}

/// Writes the refusal where an operator will find it: the org's audit trail,
/// against the run that did not move.
async fn record_gate_refusal(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
    run_id: uuid::Uuid,
    cursor: &WorkflowCursor,
    refusal: &GateRefusal,
    event_type: Option<&str>,
) -> core_db::DbResult<()> {
    core_db::audit::insert(
        conn,
        &AuditEvent {
            id: uuid::Uuid::now_v7(),
            org_id,
            actor: refusal.actor.map_or(Actor::System, Actor::Human),
            action: "workflow.approval_refused".into(),
            entity_type: Some("workflow_run".into()),
            entity_id: Some(run_id.to_string()),
            detail: json!({
                "gate": cursor.parked_node,
                "proposal_id": refusal.proposal_id,
                "event_type": event_type,
                "code": refusal.code,
                "detail": refusal.detail,
            }),
            ip: None,
            occurred_at: chrono::Utc::now(),
        },
    )
    .await
}

// ---------------------------------------------------------------------------
// The run-time authority re-check (Wave 56, `p56-node-authority`)
// ---------------------------------------------------------------------------
//
// A published graph is re-checked when it RUNS. The author's permissions are
// re-read from the org's roles and the org's node-kind switch is re-read from
// its setting, so a permission change after publish cannot leave a graph
// exercising authority nobody holds now. The pure rule is
// `WorkflowDocument::validate_authority` — the same call the publish boundary
// makes, which is what keeps the two from drifting.

/// The run a refused graph ends with, so an operator's ledger filter finds it.
const AUTHORITY_REFUSED_CODE: &str = "node_authority";

/// The audit action a refused run files.
const AUTHORITY_REFUSED_ACTION: &str = "workflow.node_authority_refused";

/// The union of the grants a set of roles carries — the same union the auth
/// layer builds a `Principal` from, so the executor asks exactly the question
/// core-api asked at publish.
fn permissions_of_roles(roles: &[core_domain::entities::Role]) -> Vec<Permission> {
    let mut out: Vec<Permission> = Vec::new();
    for role in roles {
        for permission in &role.permissions {
            if !out.contains(permission) {
                out.push(*permission);
            }
        }
    }
    out
}

/// The org's node-kind switch, read from its stored setting (defaults-first:
/// no stored value enables every executable kind).
async fn org_node_policy(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
) -> core_db::DbResult<OrgNodePolicy> {
    let raw = core_db::settings::get_org_value(
        &mut *conn,
        org_id,
        core_domain::settings::WORKFLOW_DISABLED_NODE_KINDS,
    )
    .await?;
    Ok(OrgNodePolicy::from_setting(raw.as_ref()))
}

/// Applies the authority rule to one document as it stands NOW: the author's
/// current permissions and the org's current switch. `Ok(None)` means the graph
/// may run; `Ok(Some(..))` is the refusal to record. A read failure is an
/// `Err` so the caller retries rather than trusting a stale answer.
async fn authority_gate(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
    author: uuid::Uuid,
    doc: &WorkflowDocument,
) -> core_db::DbResult<Option<WorkflowDocError>> {
    let roles = core_db::users::effective_roles_for_user(&mut *conn, author, org_id).await?;
    let permissions = permissions_of_roles(&roles);
    let policy = org_node_policy(conn, org_id).await?;
    Ok(doc.validate_authority(&permissions, &policy).err())
}

/// The audit row a refused run files: which node, which authority, which
/// author no longer holds it. The actor is the engine — the refusal is not one
/// principal's decision — and the author rides the detail so the trail answers
/// "who published this" and "whose grant changed" in one row.
fn authority_audit_event(
    org_id: uuid::Uuid,
    run_id: uuid::Uuid,
    rule_id: Option<uuid::Uuid>,
    author: uuid::Uuid,
    refusal: &WorkflowDocError,
) -> AuditEvent {
    let (node, node_type, authority, code) = match refusal {
        WorkflowDocError::NodeKindDisabled { id, node_type } => (
            id.clone(),
            node_type.clone(),
            Value::Null,
            "node_kind_disabled",
        ),
        WorkflowDocError::NodeAuthority {
            id,
            node_type,
            permission,
        } => (
            id.clone(),
            node_type.clone(),
            Value::String(permission.clone()),
            "node_authority",
        ),
        WorkflowDocError::AuthorityUnderivable {
            id,
            node_type,
            detail,
        } => (
            id.clone(),
            node_type.clone(),
            Value::String(detail.clone()),
            "authority_underivable",
        ),
        _ => (
            String::new(),
            String::new(),
            Value::Null,
            "workflow_document",
        ),
    };
    AuditEvent {
        id: uuid::Uuid::now_v7(),
        org_id,
        actor: Actor::System,
        action: AUTHORITY_REFUSED_ACTION.into(),
        entity_type: Some("workflow_run".into()),
        entity_id: Some(run_id.to_string()),
        detail: json!({
            "rule_id": rule_id,
            "author_id": author,
            "node": node,
            "node_type": node_type,
            "authority": authority,
            "code": code,
            "detail": refusal.to_string(),
        }),
        ip: None,
        occurred_at: chrono::Utc::now(),
    }
}

/// Records the refusal and ends the run as Failed with a stable code, so the
/// operator sees a run row and an audit row rather than a silent no-op.
async fn refuse_run(
    conn: &mut sqlx::PgConnection,
    org_id: uuid::Uuid,
    run_id: uuid::Uuid,
    rule_id: Option<uuid::Uuid>,
    author: uuid::Uuid,
    refusal: &WorkflowDocError,
) -> JobResult {
    if let Err(error) = core_db::audit::insert(
        &mut *conn,
        &authority_audit_event(org_id, run_id, rule_id, author, refusal),
    )
    .await
    {
        return JobResult::retry(format!("authority refusal audit write failed: {error}"));
    }
    tracing::warn!(
        run_id = %run_id,
        author_id = %author,
        refusal = %refusal,
        "workflow graph refused at run: its author no longer holds the authority it exercises"
    );
    match runs_db::finish_run(
        conn,
        org_id,
        run_id,
        RunStatus::Failed,
        Some(AUTHORITY_REFUSED_CODE),
        Some(&refusal.to_string()),
    )
    .await
    {
        Ok(()) => JobResult::done(),
        Err(error) => JobResult::retry(format!("finish_run failed: {error}")),
    }
}

// ---------------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------------

/// Drives the document from `cursor` to park or terminal. One step per
/// loop; the cursor carries the whole continuation.
async fn execute_run<E: EffectApi>(
    pool: &PgPool,
    effects: &E,
    ctx: &RunContext,
    doc: &WorkflowDocument,
    mut cursor: WorkflowCursor,
) -> JobResult {
    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(error) => return JobResult::retry(format!("db acquire failed: {error}")),
    };
    loop {
        let Some(node) = cursor.next_ready(doc).cloned() else {
            // No node ready: the document ran out of work — a clean finish.
            return match runs_db::finish_run(
                &mut conn,
                ctx.org_id,
                ctx.run_id,
                RunStatus::Succeeded,
                None,
                None,
            )
            .await
            {
                Ok(()) => JobResult::done(),
                Err(error) => JobResult::retry(format!("finish_run failed: {error}")),
            };
        };
        match run_one_node(
            &mut conn,
            effects,
            ctx,
            doc,
            &mut cursor,
            &node,
            false,
            None,
        )
        .await
        {
            NodeFlow::Continue => {
                if let Err(error) =
                    checkpoint_cursor(&mut conn, ctx.org_id, ctx.run_id, &cursor).await
                {
                    return JobResult::retry(error);
                }
            }
            NodeFlow::Parked => return park_run(&mut conn, ctx, cursor).await,
            NodeFlow::Stop(status, code, error) => {
                return match runs_db::finish_run(
                    &mut conn,
                    ctx.org_id,
                    ctx.run_id,
                    status,
                    code.as_deref(),
                    error.as_deref(),
                )
                .await
                {
                    Ok(()) => JobResult::done(),
                    Err(e) => JobResult::retry(format!("finish_run failed: {e}")),
                };
            }
        }
    }
}

/// What running one node decided the loop should do next.
enum NodeFlow {
    Continue,
    Parked,
    Stop(RunStatus, Option<String>, Option<String>),
}

/// The continuation a step row produced, stored beside its status so a
/// replay after a crash between the step write and the run checkpoint restores
/// the exact cursor instead of inferring control flow or repeating a write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StepRecovery {
    Continue {
        index: i32,
        edges: EdgeOutcome,
        #[serde(default)]
        last_error: Option<Value>,
    },
    Parked {
        cursor: Box<WorkflowCursor>,
    },
}

fn encode_step_recovery(recovery: &StepRecovery) -> Option<Value> {
    match serde_json::to_value(recovery) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(%error, "step recovery serialize failed");
            None
        }
    }
}

fn continue_recovery(cursor: &WorkflowCursor, edges: EdgeOutcome) -> Option<Value> {
    encode_step_recovery(&StepRecovery::Continue {
        index: cursor.index,
        edges,
        last_error: cursor.last_error.clone(),
    })
}

fn parked_recovery(cursor: &WorkflowCursor) -> Option<Value> {
    encode_step_recovery(&StepRecovery::Parked {
        cursor: Box::new(cursor.clone()),
    })
}

fn parse_step_recovery(value: Option<&Value>) -> Result<Option<StepRecovery>, String> {
    match value {
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|error| error.to_string()),
        None => Ok(None),
    }
}

/// What a `succeeded` step row with no stored continuation means.
enum SucceededWithoutRecovery {
    /// A terminal node (or a foreach whose body ended the run) finishes
    /// without a continuation of its own.
    Terminal,
    /// A row written before migration 0294: restore its output and infer the
    /// edge outcome the way the executor did before continuations existed.
    Legacy(Value),
    /// A non-terminal row has neither a continuation nor a recorded output.
    Missing,
}

fn succeeded_without_recovery(node_type: &str, output: Option<&Value>) -> SucceededWithoutRecovery {
    if workflow_document::is_terminal_node(node_type)
        || (node_type == FLOW_FOREACH && output.is_none())
    {
        return SucceededWithoutRecovery::Terminal;
    }
    match output {
        Some(output) => SucceededWithoutRecovery::Legacy(output.clone()),
        None => SucceededWithoutRecovery::Missing,
    }
}

fn legacy_edge_outcome(output: &Value) -> EdgeOutcome {
    if let Some(label) = output.get("branch").and_then(Value::as_str) {
        EdgeOutcome::Labels(vec![label.to_string()])
    } else if let Some(label) = output.get("case").and_then(Value::as_str) {
        EdgeOutcome::Labels(vec![label.to_string()])
    } else {
        EdgeOutcome::All
    }
}

fn apply_continue_recovery(
    cursor: &mut WorkflowCursor,
    doc: &WorkflowDocument,
    node: &WorkflowNode,
    output: Value,
    index: i32,
    edges: EdgeOutcome,
    last_error: Option<Value>,
) {
    cursor.index = index;
    cursor.record_node(&node.id, output);
    cursor.parked_node = None;
    cursor.last_error = last_error;
    match edges {
        EdgeOutcome::All => cursor.fire_all_outgoing(doc, &node.id),
        EdgeOutcome::Labels(labels) => {
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            cursor.fire_labelled(doc, &node.id, &refs);
        }
        EdgeOutcome::None => {}
    }
}

/// Whether a node whose step row is still `running` can be re-executed under
/// the SAME invocation key after a worker crash. Pure engine nodes have no
/// side effect; the three effect nodes named here settle the same ledger row
/// under the deterministic invocation key (`workflow_rfc_message_id` or the
/// per-ticket survey row). Mutable writes such as `ticket.setPriority` or
/// `ticket.addChecklistItem` are refused instead of repeating a change a
/// person may have superseded while the worker was down.
fn replay_safe_node(node_type: &str) -> bool {
    if matches!(
        node_type,
        "ticket.sendConfirmation" | "email.send" | "csat.request"
    ) {
        return true;
    }
    node_registry::get(node_type).is_some_and(|node| match node.executor {
        ExecutorPath::Condition
        | ExecutorPath::Value
        | ExecutorPath::Trigger
        | ExecutorPath::DomainQuery => true,
        ExecutorPath::Control => {
            node_type != FLOW_FOREACH
                && node_type != HUMAN_TASK
                && !workflow_document::is_parking_node(node_type)
        }
        _ => false,
    })
}

/// Runs ONE node: record the step, execute it, finish the step, apply the
/// outcome to the cursor. Shared by the main walk and a foreach body.
///
/// `in_body` is true for a `flow.foreach` body; `iteration` is the fan-out
/// index when inside one. `human.task` is the one parking node allowed in a
/// body: `run_foreach` saves its continuation cursor and re-enters here when
/// the task completes.
#[allow(clippy::too_many_arguments)]
async fn run_one_node<E: EffectApi>(
    conn: &mut sqlx::PgConnection,
    effects: &E,
    ctx: &RunContext,
    doc: &WorkflowDocument,
    cursor: &mut WorkflowCursor,
    node: &WorkflowNode,
    in_body: bool,
    iteration: Option<i32>,
) -> NodeFlow {
    // Resuming a foreach whose body parked on a human task reuses the
    // original foreach step row rather than minting a duplicate.
    if node.node_type == FLOW_FOREACH {
        if let Some(resume) = cursor.foreach_resume.get(&node.id) {
            let step_id = match uuid::Uuid::parse_str(&resume.step_id) {
                Ok(id) => id,
                Err(_) => {
                    return NodeFlow::Stop(
                        RunStatus::Failed,
                        Some("resume_state_corrupt".into()),
                        Some("foreach resume step id is not a UUID".into()),
                    )
                }
            };
            return run_foreach(conn, effects, ctx, doc, cursor, node, step_id, true).await;
        }
    }

    // A resumed human.task carries no event: reuse the parameters resolved
    // when it parked so `event.*` refs in title/form do not re-resolve to a
    // missing reference before the completed task can be consumed.
    let task_param_key = format!("{}:{}", node.id, iteration.unwrap_or(0));
    let saved_task_params = if node.node_type == HUMAN_TASK {
        cursor.task_params.get(&task_param_key).cloned()
    } else {
        None
    };
    let resolved = match saved_task_params {
        Some(params) => Ok(params),
        None => resolve_params(ctx, cursor, &node.params),
    };
    let exec_params = resolved
        .as_ref()
        .cloned()
        .unwrap_or_else(|_| node.params.clone());
    let step_index = cursor.index;
    cursor.index += 1;
    let label = node_registry::get(&node.node_type)
        .map(|n| n.label)
        .unwrap_or(node.node_type.as_str());
    // A retried start recovers its own run. If the previous attempt recorded
    // this step before failing to checkpoint the cursor, recover that attempt
    // from its stored continuation instead of inserting the same attempt again.
    let existing_step = runs_db::step_for_attempt(conn, ctx.org_id, ctx.run_id, step_index, 1)
        .await
        .ok()
        .flatten();
    let mut reuse_step = None;
    if let Some(existing) = existing_step {
        if existing.node_id != node.node_type {
            return NodeFlow::Stop(
                RunStatus::Failed,
                Some("step_recovery_mismatch".into()),
                Some(format!(
                    "step {} was recorded for {} but the cursor now names {}",
                    existing.id, existing.node_id, node.node_type
                )),
            );
        }
        let recovery = match parse_step_recovery(existing.recovery.as_ref()) {
            Ok(recovery) => recovery,
            Err(error) => {
                return NodeFlow::Stop(
                    RunStatus::Failed,
                    Some("step_recovery_corrupt".into()),
                    Some(format!(
                        "step {} carries an unreadable recovery continuation: {error}",
                        existing.id
                    )),
                )
            }
        };
        match existing.status {
            StepStatus::Running => {
                if !replay_safe_node(&node.node_type) {
                    let detail = format!(
                        "step {} ({}) was interrupted while running; rerunning it could duplicate side effects",
                        node.id, node.node_type
                    );
                    let _ = runs_db::finish_step(
                        conn,
                        ctx.org_id,
                        existing.id,
                        StepStatus::Failed,
                        None,
                        Some("step_interrupted"),
                        Some(&detail),
                        None,
                    )
                    .await;
                    return NodeFlow::Stop(
                        RunStatus::Failed,
                        Some("step_interrupted".into()),
                        Some(detail),
                    );
                }
                // A safe node (for example the deterministic Message-ID
                // confirmation) reuses its existing attempt row under the
                // same invocation key instead of colliding on insert.
                reuse_step = Some(existing);
            }
            StepStatus::Waiting => match recovery {
                Some(StepRecovery::Parked { cursor: saved }) => {
                    *cursor = *saved;
                    return NodeFlow::Parked;
                }
                _ => {
                    return NodeFlow::Stop(
                        RunStatus::Failed,
                        Some("step_recovery_missing".into()),
                        Some(format!(
                            "waiting step {} has no parked continuation to restore",
                            existing.id
                        )),
                    )
                }
            },
            StepStatus::Succeeded => match recovery {
                Some(StepRecovery::Continue {
                    index,
                    edges,
                    last_error,
                }) => {
                    let output = existing.output.unwrap_or(Value::Null);
                    apply_continue_recovery(cursor, doc, node, output, index, edges, last_error);
                    return NodeFlow::Continue;
                }
                Some(StepRecovery::Parked { .. }) => {
                    return NodeFlow::Stop(
                        RunStatus::Failed,
                        Some("step_recovery_corrupt".into()),
                        Some(format!(
                            "finished step {} carries a parked continuation",
                            existing.id
                        )),
                    )
                }
                // Migration 0294 leaves existing succeeded rows without a
                // continuation. Only a known terminal node (or a foreach
                // whose body ended the run) is terminal success; a legacy
                // non-terminal step restores its output and inferred edges
                // instead of skipping the rest of the graph.
                None => match succeeded_without_recovery(&node.node_type, existing.output.as_ref())
                {
                    SucceededWithoutRecovery::Terminal => {
                        return NodeFlow::Stop(
                            RunStatus::Succeeded,
                            existing.error_code.clone(),
                            existing.error.clone(),
                        )
                    }
                    SucceededWithoutRecovery::Legacy(output) => {
                        let index = cursor.index;
                        let last_error = cursor.last_error.clone();
                        let edges = legacy_edge_outcome(&output);
                        apply_continue_recovery(
                            cursor, doc, node, output, index, edges, last_error,
                        );
                        return NodeFlow::Continue;
                    }
                    SucceededWithoutRecovery::Missing => {
                        return NodeFlow::Stop(
                            RunStatus::Failed,
                            Some("step_recovery_missing".into()),
                            Some(format!(
                                "succeeded step {} ({}) has no continuation to restore",
                                existing.id, node.node_type
                            )),
                        )
                    }
                },
            },
            StepStatus::Failed => match recovery {
                Some(StepRecovery::Continue {
                    index,
                    edges,
                    last_error,
                }) => {
                    let output = existing.output.unwrap_or(Value::Null);
                    apply_continue_recovery(cursor, doc, node, output, index, edges, last_error);
                    return NodeFlow::Continue;
                }
                Some(StepRecovery::Parked { .. }) => {
                    return NodeFlow::Stop(
                        RunStatus::Failed,
                        Some("step_recovery_corrupt".into()),
                        Some(format!(
                            "failed step {} carries a parked continuation",
                            existing.id
                        )),
                    )
                }
                // A halt or interrupted-running failure is terminal.
                None => {
                    return NodeFlow::Stop(
                        RunStatus::Failed,
                        existing.error_code.clone(),
                        existing.error.clone(),
                    )
                }
            },
            StepStatus::Abandoned => {
                return NodeFlow::Stop(
                    RunStatus::Abandoned,
                    existing.error_code.clone(),
                    existing.error.clone(),
                )
            }
            StepStatus::Skipped => {
                return NodeFlow::Stop(
                    RunStatus::Failed,
                    Some("step_recovery_corrupt".into()),
                    Some(format!("skipped step {} cannot be resumed", existing.id)),
                )
            }
        }
    }
    let step = if let Some(existing) = reuse_step {
        existing
    } else {
        match runs_db::insert_step(
            conn,
            ctx.org_id,
            ctx.run_id,
            &NewStep {
                step_index,
                node_id: node.node_type.clone(),
                node_label: label.to_string(),
                attempt: 1,
                iteration,
                input: exec_params.clone(),
            },
        )
        .await
        {
            Ok(step) => step,
            Err(error) => {
                tracing::error!(%error, node = %node.id, "insert_step failed");
                return NodeFlow::Stop(
                    RunStatus::Failed,
                    Some("ledger_write_failed".into()),
                    Some(error.to_string()),
                );
            }
        }
    };
    let resolved_node = WorkflowNode {
        id: node.id.clone(),
        node_type: node.node_type.clone(),
        params: exec_params,
    };

    // A foreach node is intercepted before the effect dispatch: it runs its
    // body as a sub-walk. An unresolved reference falls through to the normal
    // failure handler so `onError` still applies.
    if node.node_type == FLOW_FOREACH && resolved.is_ok() {
        return run_foreach(
            conn,
            effects,
            ctx,
            doc,
            cursor,
            &resolved_node,
            step.id,
            false,
        )
        .await;
    }

    let exec = match resolved {
        Err(error) => NodeExec::Failed {
            code: "unresolved_reference".into(),
            error,
        },
        Ok(_) if node.node_type == HUMAN_TASK => {
            handle_human_task(conn, ctx, cursor, &resolved_node, iteration.unwrap_or(0)).await
        }
        Ok(_) if node.node_type == "decision.matches" => {
            handle_decision_matches(conn, ctx, &resolved_node).await
        }
        Ok(_) => {
            let invocation_key =
                format!("{}:{}:{}", node.id, iteration.unwrap_or(0), step.step_index);
            execute_node(effects, ctx, cursor, &resolved_node, &invocation_key).await
        }
    };

    // Per-step AI evidence: success carries the seam's `ai` metadata,
    // refusal/failure records the typed refusal so the ledger explains a
    // skipped or failed AI step. AI output never hides a refusal.
    let is_ai = matches!(
        workflow_document::executor_path(&node.node_type),
        Some(node_registry::ExecutorPath::Ai(_))
    );
    if is_ai {
        let evidence = match &exec {
            NodeExec::Succeeded { output, .. } => {
                let mut ai = output.get("ai").cloned().unwrap_or_else(|| json!({}));
                if let Some(obj) = ai.as_object_mut() {
                    obj.insert("nodeId".into(), json!(node.id));
                    obj.insert("nodeType".into(), json!(node.node_type));
                    obj.insert("status".into(), json!("called"));
                    obj.entry("available".to_string())
                        .or_insert_with(|| output.get("available").cloned().unwrap_or(json!(true)));
                    obj.entry("answers".to_string())
                        .or_insert_with(|| output.get("answers").cloned().unwrap_or(Value::Null));
                    obj.entry("verdicts".to_string())
                        .or_insert_with(|| output.get("verdicts").cloned().unwrap_or(Value::Null));
                }
                ai
            }
            NodeExec::Failed { code, error } => json!({
                "nodeId": node.id,
                "nodeType": node.node_type,
                "status": "refused",
                "available": false,
                "errorCode": code,
                "error": error,
            }),
            NodeExec::Parked { .. } | NodeExec::Terminal { .. } => json!({}),
        };
        if evidence != json!({}) {
            let _ = runs_db::set_step_ai(conn, ctx.org_id, step.id, &evidence).await;
        }
    }

    // A gate the EXPIRY resolved must not leave its approval behind as a
    // decision someone still owes: the run is no longer waiting on it.
    if node.node_type == FLOW_AWAIT_APPROVAL
        && cursor.parked_node.as_deref() == Some(node.id.as_str())
        && ctx.event.is_null()
        && !matches!(&exec, NodeExec::Parked { .. })
    {
        close_expired_gate(conn, ctx, cursor, node).await;
    }
    match exec {
        NodeExec::Parked {
            wake_at,
            wake_on,
            received,
        } => {
            // A gate files its pending approval BEFORE the run parks, and the
            // cursor carries the row's id. A run parked on a decision nobody
            // was asked to make is the failure this binds away.
            if node.node_type == FLOW_AWAIT_APPROVAL && !in_body {
                match file_pending_approval(conn, ctx, node).await {
                    Ok(proposal_id) => {
                        cursor
                            .approvals
                            .insert(node.id.clone(), proposal_id.to_string());
                    }
                    Err(error) => {
                        let _ = runs_db::finish_step(
                            conn,
                            ctx.org_id,
                            step.id,
                            StepStatus::Failed,
                            None,
                            Some("approval_filing_failed"),
                            Some(&error),
                            None,
                        )
                        .await;
                        return NodeFlow::Stop(
                            RunStatus::Failed,
                            Some("approval_filing_failed".into()),
                            Some(error),
                        );
                    }
                }
            }
            // The step is parked, not finished: the continuation resumes it.
            let out = json!({ "parked": true, "wake_at": wake_at.map(|t| t.to_rfc3339()), "wake_on": wake_on });
            cursor.parked_node = Some(node.id.clone());
            cursor.wake_at = wake_at.map(|t| t.to_rfc3339());
            cursor.wake_on = wake_on;
            if !received.is_empty() {
                cursor
                    .received
                    .insert(node.id.clone(), received.into_iter().collect());
            }
            let recovery = parked_recovery(cursor);
            let _ = runs_db::park_step(conn, ctx.org_id, step.id, out, recovery).await;
            NodeFlow::Parked
        }
        NodeExec::Terminal {
            status,
            code,
            error,
        } => {
            let _ = runs_db::finish_step(
                conn,
                ctx.org_id,
                step.id,
                terminal_step_status(status),
                None,
                code.as_deref(),
                error.as_deref(),
                None,
            )
            .await;
            cursor.parked_node = None;
            NodeFlow::Stop(status, code, error)
        }
        NodeExec::Failed { code, error } => {
            let failure_output = if is_ai {
                json!({
                    "error": error,
                    "errorCode": code,
                    "available": false,
                    "skipped": true,
                })
            } else {
                json!({ "error": error, "errorCode": code })
            };
            cursor.last_error = Some(json!({
                "failedNode": node.id,
                "errorClass": code,
                "stepInput": resolved_node.params,
                "error": error,
            }));
            match node.on_error() {
                workflow_document::OnError::Halt => {
                    let _ = runs_db::finish_step(
                        conn,
                        ctx.org_id,
                        step.id,
                        StepStatus::Failed,
                        None,
                        Some(&code),
                        Some(&error),
                        None,
                    )
                    .await;
                    NodeFlow::Stop(RunStatus::Failed, Some(code), Some(error))
                }
                workflow_document::OnError::Continue => {
                    cursor.record_node(&node.id, failure_output.clone());
                    cursor.fire_all_outgoing(doc, &node.id);
                    let recovery = continue_recovery(cursor, EdgeOutcome::All);
                    let _ = runs_db::finish_step(
                        conn,
                        ctx.org_id,
                        step.id,
                        StepStatus::Failed,
                        Some(failure_output),
                        Some(&code),
                        Some(&error),
                        recovery,
                    )
                    .await;
                    NodeFlow::Continue
                }
                workflow_document::OnError::Route => {
                    cursor.record_node(&node.id, failure_output.clone());
                    cursor.fire_labelled(doc, &node.id, &[ERROR_LABEL]);
                    let recovery = continue_recovery(
                        cursor,
                        EdgeOutcome::Labels(vec![ERROR_LABEL.to_string()]),
                    );
                    let _ = runs_db::finish_step(
                        conn,
                        ctx.org_id,
                        step.id,
                        StepStatus::Failed,
                        Some(failure_output),
                        Some(&code),
                        Some(&error),
                        recovery,
                    )
                    .await;
                    NodeFlow::Continue
                }
            }
        }
        NodeExec::Succeeded { output, edges } => {
            cursor.record_node(&node.id, output.clone());
            cursor.parked_node = None;
            match &edges {
                EdgeOutcome::All => cursor.fire_all_outgoing(doc, &node.id),
                EdgeOutcome::Labels(labels) => {
                    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                    cursor.fire_labelled(doc, &node.id, &refs);
                }
                EdgeOutcome::None => {}
            }
            let recovery = continue_recovery(cursor, edges);
            let _ = runs_db::finish_step(
                conn,
                ctx.org_id,
                step.id,
                StepStatus::Succeeded,
                Some(output),
                None,
                None,
                recovery,
            )
            .await;
            NodeFlow::Continue
        }
    }
}

// ---------------------------------------------------------------------------
// human.task: first-class human work
// ---------------------------------------------------------------------------

fn notification_ticket_id(ctx: &RunContext) -> Option<uuid::Uuid> {
    (ctx.subject_kind == Some(AutomationSubjectKind::Ticket))
        .then_some(ctx.subject_id)
        .flatten()
}

fn subject_client_id(ctx: &RunContext) -> Option<uuid::Uuid> {
    if ctx.subject_kind == Some(AutomationSubjectKind::Client) {
        return ctx.subject_id;
    }
    ctx.subject
        .get("client_id")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
}

fn task_output_from_row(row: &core_db::workflow_tasks::TaskRow) -> Value {
    let files: Vec<uuid::Uuid> =
        serde_json::from_value(row.completion_files.clone()).unwrap_or_default();
    // An unchecked optional checkbox is absent from the submitted form. Give
    // it its real false value so downstream $refs can read the field instead
    // of failing as an unresolved reference.
    let mut fields = row.completion_fields.clone();
    if let Ok(form) = serde_json::from_value::<Vec<FormField>>(row.form.clone()) {
        if let Some(map) = fields.as_object_mut() {
            for field in form {
                if field.kind == FormFieldKind::Checkbox && !map.contains_key(&field.key) {
                    map.insert(field.key, Value::Bool(false));
                }
            }
        }
    }
    workflow_tasks::task_output(
        row.id,
        row.status,
        row.completed_by,
        row.completed_at.or(row.expired_at),
        row.completion_note.as_deref(),
        &fields,
        &files,
        row.waiver_reason.as_deref(),
    )
}

async fn notify_task_assigned(
    conn: &mut sqlx::PgConnection,
    ctx: &RunContext,
    task: &core_db::workflow_tasks::TaskRow,
) {
    let candidates = if let Some(user_id) = task.assignee_user_id {
        vec![user_id]
    } else if let Some(role) = task.assignee_role.as_deref() {
        core_db::workflow_tasks::role_recipient_ids(&mut *conn, ctx.org_id, role)
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // A notification carries the task title and instructions, so its
    // recipients must pass the same client-scope check the inbox and task
    // detail routes enforce.
    let recipients = match task.client_id {
        None => candidates,
        Some(client_id) => {
            let restricted =
                match core_db::clients::get_client(&mut *conn, ctx.org_id, client_id).await {
                    Ok(client) => client.restricted_to,
                    Err(error) => {
                        // Fail closed: a lookup failure must not widen a
                        // restricted client's notification audience to everyone.
                        tracing::warn!(
                            %error,
                            task_id = %task.id,
                            client_id = %client_id,
                            "task notification skipped: client scope lookup failed"
                        );
                        return;
                    }
                };
            let mut allowed = Vec::new();
            for user_id in candidates {
                if restricted.is_empty() || restricted.contains(&user_id) {
                    allowed.push(user_id);
                    continue;
                }
                let roles =
                    core_db::users::effective_roles_for_user(&mut *conn, user_id, ctx.org_id)
                        .await
                        .unwrap_or_default();
                if roles.iter().any(|role| {
                    matches!(
                        role.builtin,
                        Some(core_domain::policy::BuiltinRole::Owner)
                            | Some(core_domain::policy::BuiltinRole::Admin)
                    )
                }) {
                    allowed.push(user_id);
                }
            }
            allowed
        }
    };
    let ticket_id = notification_ticket_id(ctx);
    let body = task.instructions.as_deref();
    for user_id in recipients {
        let pref = match core_db::notifications::effective_preference(
            &mut *conn,
            ctx.org_id,
            user_id,
            core_domain::entities::NotificationKind::WorkflowTask.as_str(),
        )
        .await
        {
            Ok(pref) => pref,
            Err(_) => continue,
        };
        if !pref.in_app {
            continue;
        }
        let notification_id = uuid::Uuid::now_v7();
        let title = format!("Workflow task: {}", task.title);
        if core_db::notifications::insert(
            &mut *conn,
            notification_id,
            ctx.org_id,
            user_id,
            core_domain::entities::NotificationKind::WorkflowTask.as_str(),
            ticket_id,
            &title,
            body,
        )
        .await
        .is_err()
        {
            continue;
        }
        let _ = emit_worker_event(
            &mut *conn,
            ctx.org_id,
            core_domain::events::types::NOTIFICATION_CREATED,
            "notification",
            Some(&notification_id.to_string()),
            &json!({
                "user_id": user_id,
                "kind": "workflow_task",
                "ticket_id": ticket_id,
                "title": title,
            }),
        )
        .await;
    }
    let _ = emit_worker_event(
        &mut *conn,
        ctx.org_id,
        core_domain::events::types::WORKFLOW_TASK_ASSIGNED,
        "workflow_task",
        Some(&task.id.to_string()),
        &json!({
            "task_id": task.id,
            "run_id": task.run_id,
            "assignee_kind": task.assignee_kind,
            "assignee_user_id": task.assignee_user_id,
            "assignee_role": task.assignee_role,
            "title": task.title,
        }),
    )
    .await;
    let _ = core_db::audit::insert(
        &mut *conn,
        &AuditEvent {
            id: uuid::Uuid::now_v7(),
            org_id: ctx.org_id,
            actor: Actor::Human(ctx.actor_user_id),
            action: "workflow.task_assigned".into(),
            entity_type: Some("workflow_task".into()),
            entity_id: Some(task.id.to_string()),
            detail: json!({
                "run_id": ctx.run_id,
                "node_id": task.node_id,
                "assignee_kind": task.assignee_kind,
                "assignee_user_id": task.assignee_user_id,
                "assignee_role": task.assignee_role,
                "due_at": task.due_at,
                "expires_at": task.expires_at,
            }),
            ip: None,
            occurred_at: chrono::Utc::now(),
        },
    )
    .await;
}

fn expiry_outcome(expired: &core_db::workflow_tasks::TaskRow, spec: &HumanTaskSpec) -> NodeExec {
    let output = task_output_from_row(expired);
    match spec.expires_on {
        workflow_tasks::ExpiryAction::Fail => NodeExec::Terminal {
            status: RunStatus::Failed,
            code: Some("human_task_expired".into()),
            error: Some("human task expired without completion".into()),
        },
        workflow_tasks::ExpiryAction::Route => NodeExec::Succeeded {
            output,
            edges: EdgeOutcome::Labels(vec![ERROR_LABEL.to_string()]),
        },
        workflow_tasks::ExpiryAction::Continue => NodeExec::Succeeded {
            output,
            edges: EdgeOutcome::All,
        },
    }
}

async fn handle_human_task(
    conn: &mut sqlx::PgConnection,
    ctx: &RunContext,
    cursor: &mut WorkflowCursor,
    node: &WorkflowNode,
    iteration: i32,
) -> NodeExec {
    let spec = match HumanTaskSpec::from_params(&node.params) {
        Ok(spec) => spec,
        Err(error) => {
            return NodeExec::Failed {
                code: "human_task_invalid".into(),
                error: error.to_string(),
            }
        }
    };
    let existing = if let Some(id) = cursor
        .tasks
        .get(&node.id)
        .and_then(|raw| uuid::Uuid::parse_str(raw).ok())
    {
        core_db::workflow_tasks::get_task(conn, ctx.org_id, id)
            .await
            .ok()
    } else {
        core_db::workflow_tasks::get_task_for_node(
            conn, ctx.org_id, ctx.run_id, &node.id, iteration,
        )
        .await
        .ok()
    };
    let now = chrono::Utc::now();
    let task = match existing {
        Some(task) => task,
        None => {
            let (kind, user_id, role) =
                match spec.assignee.kind {
                    AssigneeKind::User => ("user", spec.assignee.user_id, None),
                    AssigneeKind::Role => ("role", None, spec.assignee.role.clone()),
                    AssigneeKind::Starter => (
                        "starter",
                        Some(ctx.starter_user_id.unwrap_or(ctx.actor_user_id)),
                        None,
                    ),
                    AssigneeKind::SubjectOwner => match ctx.subject_owner_id {
                        Some(owner) => ("subject_owner", Some(owner), None),
                        None => return NodeExec::Failed {
                            code: "human_task_unassigned".into(),
                            error:
                                "assignee rule subject_owner found no owner/assignee on the subject"
                                    .into(),
                        },
                    },
                    AssigneeKind::Any => ("any", None, Some("*".to_string())),
                };
            if kind == "user" && user_id.is_none() {
                return NodeExec::Failed {
                    code: "human_task_unassigned".into(),
                    error: "assignee rule user requires a userId".into(),
                };
            }
            let (due_at, expires_at) = spec.schedule(now);
            let new_task = core_db::workflow_tasks::NewTask {
                org_id: ctx.org_id,
                run_id: ctx.run_id,
                rule_id: ctx.rule_id,
                node_id: node.id.clone(),
                iteration,
                title: spec.title.clone(),
                instructions: spec.instructions.clone(),
                assignee_kind: kind.to_string(),
                assignee_user_id: user_id,
                assignee_role: role,
                subject_kind: ctx.subject_kind.map(|k| k.as_str().to_string()),
                subject_id: ctx.subject_id,
                client_id: subject_client_id(ctx),
                due_at,
                expires_at,
                form: serde_json::to_value(&spec.fields).unwrap_or_else(|_| json!([])),
                checklist: json!(spec.checklist),
                evidence: serde_json::to_value(&spec.evidence).unwrap_or_else(|_| json!({})),
            };
            let task =
                match core_db::workflow_tasks::insert_task(conn, uuid::Uuid::now_v7(), &new_task)
                    .await
                {
                    Ok(task) => task,
                    Err(error) => {
                        return NodeExec::Failed {
                            code: "human_task_create_failed".into(),
                            error: format!("could not create human task: {error}"),
                        }
                    }
                };
            notify_task_assigned(conn, ctx, &task).await;
            task
        }
    };
    cursor.tasks.insert(node.id.clone(), task.id.to_string());
    let task_param_key = format!("{}:{}", node.id, iteration);
    if task.status == TaskStatus::Open {
        cursor
            .task_params
            .insert(task_param_key.clone(), node.params.clone());
    } else {
        cursor.task_params.remove(&task_param_key);
    }
    match task.status {
        TaskStatus::Completed | TaskStatus::Waived => NodeExec::Succeeded {
            output: task_output_from_row(&task),
            edges: EdgeOutcome::All,
        },
        TaskStatus::Expired => expiry_outcome(&task, &spec),
        TaskStatus::Cancelled => NodeExec::Failed {
            code: "human_task_cancelled".into(),
            error: "human task was cancelled".into(),
        },
        TaskStatus::Open => {
            if now >= task.expires_at {
                let expired = match core_db::workflow_tasks::expire_task(
                    conn, ctx.org_id, task.id, now,
                )
                .await
                {
                    Ok(expired) => expired,
                    // A completion/waiver racing the expiry wake won the open
                    // row first: re-read it and let that actor's outcome stand
                    // rather than failing the run.
                    Err(_) => match core_db::workflow_tasks::get_task(conn, ctx.org_id, task.id)
                        .await
                    {
                        Ok(current) => {
                            return match current.status {
                                TaskStatus::Completed | TaskStatus::Waived => NodeExec::Succeeded {
                                    output: task_output_from_row(&current),
                                    edges: EdgeOutcome::All,
                                },
                                TaskStatus::Cancelled => NodeExec::Failed {
                                    code: "human_task_cancelled".into(),
                                    error: "human task was cancelled".into(),
                                },
                                TaskStatus::Open => NodeExec::Failed {
                                    code: "human_task_expire_failed".into(),
                                    error: "human task could not be expired while still open"
                                        .into(),
                                },
                                TaskStatus::Expired => expiry_outcome(&current, &spec),
                            };
                        }
                        Err(error) => {
                            return NodeExec::Failed {
                                code: "human_task_expire_failed".into(),
                                error: format!("could not reload human task: {error}"),
                            }
                        }
                    },
                };
                let _ = emit_worker_event(
                    &mut *conn,
                    ctx.org_id,
                    core_domain::events::types::WORKFLOW_TASK_EXPIRED,
                    "workflow_task",
                    Some(&expired.id.to_string()),
                    &json!({
                        "task_id": expired.id,
                        "run_id": expired.run_id,
                        "expired_at": expired.expired_at,
                    }),
                )
                .await;
                let _ = core_db::audit::insert(
                    &mut *conn,
                    &AuditEvent {
                        id: uuid::Uuid::now_v7(),
                        org_id: ctx.org_id,
                        actor: Actor::System,
                        action: "workflow.task_expired".into(),
                        entity_type: Some("workflow_task".into()),
                        entity_id: Some(expired.id.to_string()),
                        detail: json!({
                            "run_id": expired.run_id,
                            "node_id": expired.node_id,
                            "on_expiry": match spec.expires_on {
                                workflow_tasks::ExpiryAction::Fail => "fail",
                                workflow_tasks::ExpiryAction::Route => "route",
                                workflow_tasks::ExpiryAction::Continue => "continue",
                            },
                        }),
                        ip: None,
                        occurred_at: chrono::Utc::now(),
                    },
                )
                .await;
                expiry_outcome(&expired, &spec)
            } else {
                NodeExec::Parked {
                    wake_at: Some(task.expires_at),
                    wake_on: None,
                    received: vec![],
                }
            }
        }
    }
}

/// Evaluates `decision.matches` against the newest recorded decision
/// answers for the run's subject. Reads answers a previous call bought —
/// no model call, no live spend.
async fn handle_decision_matches(
    conn: &mut sqlx::PgConnection,
    ctx: &RunContext,
    node: &WorkflowNode,
) -> NodeExec {
    let surface = node
        .params
        .get("surface")
        .and_then(Value::as_str)
        .unwrap_or("");
    let question = node
        .params
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("");
    let operator = node
        .params
        .get("operator")
        .and_then(Value::as_str)
        .unwrap_or("");
    let threshold = node.params.get("threshold").and_then(Value::as_f64);
    let confidence_path = node
        .params
        .get("confidencePath")
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(entity_id) = ctx.subject_id else {
        return NodeExec::Succeeded {
            output: json!({
                "matched": false,
                "surface": surface,
                "question": question,
                "answer": null,
                "reason": "no_subject",
            }),
            edges: EdgeOutcome::All,
        };
    };
    let entity_type = ctx.subject_kind.map(|k| k.as_str()).unwrap_or("ticket");
    let answers = match core_db::decision::latest_answers_for_entity(
        &mut *conn,
        ctx.org_id,
        surface,
        entity_type,
        entity_id,
    )
    .await
    {
        Ok(Some(row)) => row.answers,
        Ok(None) => {
            return NodeExec::Succeeded {
                output: json!({
                    "matched": false,
                    "surface": surface,
                    "question": question,
                    "answer": null,
                    "reason": "no_recorded_answer",
                }),
                edges: EdgeOutcome::All,
            }
        }
        Err(error) => {
            return NodeExec::Failed {
                code: "decision_answer_lookup_failed".into(),
                error: error.to_string(),
            }
        }
    };
    let Some(entry) = answers.get(question) else {
        return NodeExec::Succeeded {
            output: json!({
                "matched": false,
                "surface": surface,
                "question": question,
                "answer": null,
                "reason": "question_not_in_answer",
            }),
            edges: EdgeOutcome::All,
        };
    };
    let numeric = |value: &Value| -> Option<f64> {
        match value {
            Value::Number(n) => n.as_f64(),
            Value::Array(items) => Some(items.iter().filter_map(Value::as_f64).sum()),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    };
    let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
    let primary = if kind == "score" {
        entry.get("level").and_then(numeric)
    } else {
        None
    }
    .or_else(|| entry.get("confidence").and_then(numeric))
    .or_else(|| entry.get("probability").and_then(numeric))
    .or_else(|| entry.get("level").and_then(numeric));
    let picked = entry.get("picked_label").and_then(Value::as_str);
    let matched = match operator {
        "confidence_gte" => {
            let path = confidence_path.as_deref().unwrap_or("confidence");
            let value = path
                .split('.')
                .filter(|s| !s.is_empty())
                .try_fold(entry, |cur, seg| cur.get(seg))
                .and_then(numeric);
            match (value, threshold) {
                (Some(value), Some(want)) => value >= want,
                _ => false,
            }
        }
        "gte" => match (primary, threshold) {
            (Some(value), Some(want)) => value >= want,
            _ => false,
        },
        "lte" => match (primary, threshold) {
            (Some(value), Some(want)) => value <= want,
            _ => false,
        },
        "eq" => match (primary, threshold) {
            (Some(value), Some(want)) => (value - want).abs() < f64::EPSILON,
            _ => picked.is_some_and(|label| {
                threshold.is_some_and(|want| label.eq_ignore_ascii_case(&want.to_string()))
            }),
        },
        "neq" => match (primary, threshold) {
            (Some(value), Some(want)) => (value - want).abs() >= f64::EPSILON,
            _ => true,
        },
        other => {
            return NodeExec::Failed {
                code: "decision_operator_unknown".into(),
                error: format!("unknown decision.matches operator {other:?}"),
            }
        }
    };
    NodeExec::Succeeded {
        output: json!({
            "matched": matched,
            "surface": surface,
            "question": question,
            "answer": entry,
        }),
        edges: EdgeOutcome::All,
    }
}

/// Runs a `flow.foreach`'s body once per item, bounded by the node's cap.
/// The body is a sub-document (see `WorkflowDocument::foreach_body`), so its
/// nodes never enter the main walk; each body node records its own step on
/// the SAME run, and the step index continues monotonically across items.
///
/// A body containing `human.task` may park: the in-flight item index, its
/// sub-cursor and the foreach step id are saved in the main cursor, and a
/// wake re-enters here at the saved item. Every other parking node stays
/// refused at author time.
#[allow(clippy::too_many_arguments)]
async fn run_foreach<E: EffectApi>(
    conn: &mut sqlx::PgConnection,
    effects: &E,
    ctx: &RunContext,
    doc: &WorkflowDocument,
    cursor: &mut WorkflowCursor,
    node: &WorkflowNode,
    step_id: uuid::Uuid,
    resumed: bool,
) -> NodeFlow {
    let saved = if resumed {
        cursor.foreach_resume.remove(&node.id).map(|b| *b)
    } else {
        None
    };
    if saved.is_some() {
        // The wake satisfied the body node that parked, not the foreach
        // container: the saved sub-cursor carries the parked node id.
        cursor.parked_node = None;
        cursor.wake_at = None;
        cursor.wake_on = None;
    }
    let items = if let Some(resume) = &saved {
        // A wake iterates the exact collection resolved at first entry, even
        // if the event/subject/input source changed while the body parked.
        resume.collection.clone()
    } else {
        let collection = node
            .params
            .get("collection")
            .and_then(Value::as_str)
            .unwrap_or("");
        cursor
            .outputs
            .get(collection)
            .map(collection_items)
            .or_else(|| {
                // collections can also come from a node id whose output carries
                // `items`, or from a `$ref`-resolved array parameter
                node.params
                    .get("collection")
                    .and_then(Value::as_array)
                    .cloned()
            })
            .unwrap_or_default()
    };
    let cap = node
        .params
        .get("maxItems")
        .and_then(Value::as_i64)
        .unwrap_or(workflow_document::DEFAULT_FOREACH_CAP);
    if items.len() as i64 > cap {
        let error = format!("collection has {} items, above the cap {cap}", items.len());
        let _ = runs_db::finish_step(
            conn,
            ctx.org_id,
            step_id,
            StepStatus::Failed,
            None,
            Some("foreach_over_cap"),
            Some(&error),
            None,
        )
        .await;
        return NodeFlow::Stop(
            RunStatus::Failed,
            Some("foreach_over_cap".into()),
            Some(error),
        );
    }

    let body = doc.foreach_body(&node.id);
    let body_doc = body_document(doc, &body);
    let (start_index, mut saved_sub, saved_item) = match saved {
        Some(resume) => (resume.item_index, Some(resume.sub), Some(resume.item)),
        None => (0, None, None),
    };
    let mut processed = 0usize;
    for i in start_index..items.len() {
        let item = if i == start_index {
            saved_item.clone().unwrap_or_else(|| items[i].clone())
        } else {
            items[i].clone()
        };
        let mut sub = saved_sub.take().unwrap_or_else(|| {
            let mut sub = WorkflowCursor::start();
            sub.index = cursor.index;
            sub.inputs = ctx.inputs.clone();
            for (key, value) in &cursor.outputs {
                sub.outputs.insert(key.clone(), value.clone());
            }
            sub
        });
        if !sub.outputs.contains_key("item") {
            sub.outputs.insert("item".to_string(), item.clone());
            sub.outputs
                .insert(node.id.clone(), json!({ "item": item, "index": i }));
        }
        while let Some(body_node) = sub.next_ready(&body_doc).cloned() {
            match Box::pin(run_one_node(
                conn,
                effects,
                ctx,
                &body_doc,
                &mut sub,
                &body_node,
                true,
                Some(i as i32),
            ))
            .await
            {
                NodeFlow::Continue => {}
                NodeFlow::Parked => {
                    cursor.index = sub.index;
                    cursor.parked_node = sub.parked_node.clone();
                    cursor.wake_at = sub.wake_at.clone();
                    cursor.wake_on = sub.wake_on.clone();
                    cursor.tasks = sub.tasks.clone();
                    cursor.task_params = sub.task_params.clone();
                    // Preserve task ids created so far in earlier items too.
                    cursor.foreach_resume.insert(
                        node.id.clone(),
                        Box::new(ForeachResume {
                            item_index: i,
                            item: item.clone(),
                            collection: items.clone(),
                            sub,
                            step_id: step_id.to_string(),
                        }),
                    );
                    let recovery = parked_recovery(cursor);
                    let _ = runs_db::park_step(
                        conn,
                        ctx.org_id,
                        step_id,
                        json!({ "foreachWaiting": true, "itemIndex": i }),
                        recovery,
                    )
                    .await;
                    return NodeFlow::Parked;
                }
                NodeFlow::Stop(status, code, error) => {
                    cursor.index = sub.index;
                    let _ = runs_db::finish_step(
                        conn,
                        ctx.org_id,
                        step_id,
                        terminal_step_status(status),
                        None,
                        code.as_deref(),
                        error.as_deref(),
                        None,
                    )
                    .await;
                    return NodeFlow::Stop(status, code, error);
                }
            }
        }
        cursor.index = sub.index;
        processed += 1;
    }

    let output = json!({
        "processed": items.len().max(processed),
        "batches": 1,
        "item": items.last().cloned().unwrap_or(Value::Null),
    });
    cursor.record_node(&node.id, output.clone());
    cursor.foreach_resume.remove(&node.id);
    cursor.fire_all_outgoing(doc, &node.id);
    let recovery = continue_recovery(cursor, EdgeOutcome::All);
    let _ = runs_db::finish_step(
        conn,
        ctx.org_id,
        step_id,
        StepStatus::Succeeded,
        Some(output),
        None,
        None,
        recovery,
    )
    .await;
    NodeFlow::Continue
}

/// The sub-document a foreach body runs: the body's nodes and the edges
/// between them. An edge that leaves the body is dropped — a body node
/// continues to the foreach's non-body edge through the MAIN walk, not
/// here.
fn body_document(
    doc: &WorkflowDocument,
    body: &std::collections::BTreeSet<String>,
) -> WorkflowDocument {
    WorkflowDocument {
        version: doc.version.clone(),
        nodes: doc
            .nodes
            .iter()
            .filter(|n| body.contains(&n.id))
            .cloned()
            .collect(),
        edges: doc
            .edges
            .iter()
            .filter(|e| body.contains(&e.from) && body.contains(&e.to))
            .cloned()
            .collect(),
        loop_max_depth: 1,
        inputs: doc.inputs.clone(),
        execution_mode: None,
        subject_kinds: Vec::new(),
        duplicate_policy: Default::default(),
        allow_new_subject: false,
    }
}

/// Parks the run: writes the cursor and wake coordinates to the ledger and
/// enqueues the `workflow.resume` job that will wake it. The wake is a
/// QUEUE job with the right `run_after` — never `schedule_retry`, which
/// carries a bounded attempt budget and would die overnight (spec trap ii).
async fn park_run(
    conn: &mut sqlx::PgConnection,
    ctx: &RunContext,
    cursor: WorkflowCursor,
) -> JobResult {
    let cursor_value = match serde_json::to_value(&cursor) {
        Ok(value) => value,
        Err(error) => return JobResult::retry(format!("cursor serialize failed: {error}")),
    };
    let wake_on = cursor.wake_on.clone();
    // The cursor stores the wake-at as an RFC3339 string (so the cursor is
    // pure JSON); the ledger and the queue want a real instant.
    let wake_at = cursor
        .wake_at
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&chrono::Utc));
    if let Err(error) = runs_db::park_run(
        conn,
        ctx.org_id,
        ctx.run_id,
        cursor_value.clone(),
        wake_at,
        wake_on.as_deref(),
    )
    .await
    {
        return JobResult::retry(format!("park_run failed: {error}"));
    }
    // Enqueue the wake. A time wake is due at wake_at; an event wake with no
    // time bound is due only when the event arrives, so it is woken by the
    // waiters path instead — but a run with BOTH a time bound and an event
    // bound must still wake at the time. So: enqueue due at wake_at when
    // there is one, else leave the wait to the waiters index.
    if let Some(wake_at) = wake_at {
        let job = NewJob {
            org_id: ctx.org_id,
            kind: WORKFLOW_RESUME_JOB.to_string(),
            payload: json!({ "op": "resume", "run_id": ctx.run_id }),
            max_attempts: crate::queue_runner::queue_max_attempts(),
        };
        if let Err(error) = core_db::queue::enqueue_after(conn, &job, wake_at).await {
            tracing::error!(%error, run_id = %ctx.run_id, "workflow wake enqueue failed");
            return JobResult::retry("wake enqueue failed");
        }
    }
    JobResult::done()
}

/// Files the gate's pending approval and returns the `agent_proposals` row it
/// created.
///
/// The gate rides the queue the product already has: one proposal row, the
/// existing decision route, the existing audit trail and the existing surface.
/// `entity` marks it a workflow approval (approving it applies nothing — the
/// run's continuation is the effect), `entity_id` is the run, and
/// `proposed_value` is the [`GateRequest`] the approver reads.
///
/// The row, its audit entry and its `agent_proposal.created` event commit in
/// one transaction, so the queue and the event cannot disagree about a gate
/// having been filed.
async fn file_pending_approval(
    conn: &mut sqlx::PgConnection,
    ctx: &RunContext,
    node: &WorkflowNode,
) -> Result<uuid::Uuid, String> {
    let request = GateRequest::from_params(&node.id, &node.params)?;
    let proposed_value = serde_json::to_value(&request)
        .map_err(|error| format!("gate request serialization failed: {error}"))?;
    let proposal_id = uuid::Uuid::now_v7();
    let agent_ref = format!("workflow-run:{}", ctx.run_id);
    let fields = core_db::agent_platform::ProposalFields {
        entity: workflow_approvals::GATE_ENTITY.to_string(),
        entity_id: Some(ctx.run_id),
        // The op names what approval permits: the run continues. Nothing is
        // applied by the approval itself (the queue only applies approved
        // ticket updates), so the row is the decision record and the engine is
        // what moves the run.
        op: "update".to_string(),
        // A gate writes nothing, so there is no before value to diff; the run
        // and the gate ride `entity_id` and `proposed_value`.
        before_value: Value::Null,
        proposed_value,
        classification: "internal".to_string(),
        capability: None,
        dial_mode: "proposed".to_string(),
        base_version: 0,
        agent_kind: "agent".to_string(),
        agent_ref: agent_ref.clone(),
        skill_slug: None,
        skill_version: None,
        rule_set_hash: None,
        session_id: None,
        tool: None,
        // Neither the author nor a single approver: a gate is decided by its
        // approver list alone, and the decision route enforces that list.
        // Setting `for_user` here would add the proposal-owner fallback on top
        // of the gate's own rule and widen it past what the author wrote.
        for_user: None,
        rationale: request.prompt.clone(),
    };
    let mut tx = conn
        .begin()
        .await
        .map_err(|error| format!("approval transaction failed: {error}"))?;
    let row = core_db::agent_platform::insert_proposal(&mut tx, proposal_id, ctx.org_id, &fields)
        .await
        .map_err(|error| format!("approval insert failed: {error}"))?;
    core_db::audit::insert(
        &mut *tx,
        &AuditEvent {
            id: uuid::Uuid::now_v7(),
            org_id: ctx.org_id,
            actor: Actor::Human(ctx.actor_user_id),
            action: "agent_proposal.created".into(),
            entity_type: Some("agent_proposal".into()),
            entity_id: Some(row.id.to_string()),
            detail: json!({
                "entity": workflow_approvals::GATE_ENTITY,
                "entity_id": ctx.run_id,
                "op": "update",
                "classification": "internal",
                "dial_mode": "proposed",
                "agent_ref": agent_ref,
                "gate": request.gate,
            }),
            ip: None,
            occurred_at: chrono::Utc::now(),
        },
    )
    .await
    .map_err(|error| format!("approval audit failed: {error}"))?;
    core_db::outbox::insert(
        &mut tx,
        uuid::Uuid::now_v7(),
        ctx.org_id,
        core_domain::events::types::AGENT_PROPOSAL_CREATED,
        "agent_proposal",
        Some(row.id.to_string().as_str()),
        &json!({
            "proposal_id": row.id,
            "entity": workflow_approvals::GATE_ENTITY,
            "entity_id": ctx.run_id,
            "op": "update",
            "classification": "internal",
            "dial_mode": "proposed",
            "agent_ref": agent_ref,
            "skill_slug": Value::Null,
            "skill_version": Value::Null,
        }),
    )
    .await
    .map_err(|error| format!("approval event failed: {error}"))?;
    tx.commit()
        .await
        .map_err(|error| format!("approval commit failed: {error}"))?;
    Ok(row.id)
}

/// Closes a gate's approval after the expiry resolved the run without it.
///
/// The row would otherwise sit in the queue as a decision someone still owes
/// on a run that is no longer waiting. Only the untouched `proposed` row is
/// closed, so a gate that was decided keeps its decision; the audit row says
/// the system closed it, because nobody decided.
async fn close_expired_gate(
    conn: &mut sqlx::PgConnection,
    ctx: &RunContext,
    cursor: &WorkflowCursor,
    node: &WorkflowNode,
) {
    let Some(proposal_id) = cursor
        .approvals
        .get(&node.id)
        .and_then(|bound| uuid::Uuid::parse_str(bound).ok())
    else {
        return;
    };
    let note = "the workflow gate expired before a decision";
    match core_db::agent_platform::withdraw_expired_gate(conn, ctx.org_id, proposal_id, note).await
    {
        Ok(None) => {}
        Ok(Some(_)) => {
            let _ = core_db::audit::insert(
                conn,
                &AuditEvent {
                    id: uuid::Uuid::now_v7(),
                    org_id: ctx.org_id,
                    actor: Actor::System,
                    action: "agent_proposal.expired".into(),
                    entity_type: Some("agent_proposal".into()),
                    entity_id: Some(proposal_id.to_string()),
                    detail: json!({
                        "proposal_id": proposal_id,
                        "run_id": ctx.run_id,
                        "gate": node.id,
                        "reason": note,
                    }),
                    ip: None,
                    occurred_at: chrono::Utc::now(),
                },
            )
            .await;
        }
        Err(error) => {
            tracing::warn!(%error, %proposal_id, "closing an expired gate approval failed");
        }
    }
}

/// Maps a terminal run status onto the step status its terminating node
/// records.
fn terminal_step_status(status: RunStatus) -> StepStatus {
    match status {
        RunStatus::Succeeded => StepStatus::Succeeded,
        RunStatus::Failed => StepStatus::Failed,
        RunStatus::Abandoned => StepStatus::Abandoned,
        RunStatus::Running | RunStatus::Waiting => StepStatus::Succeeded,
    }
}

// ---------------------------------------------------------------------------
// Node execution
// ---------------------------------------------------------------------------

/// What executing one node produced.
enum NodeExec {
    Succeeded {
        output: Value,
        edges: EdgeOutcome,
    },
    Failed {
        code: String,
        error: String,
    },
    Parked {
        wake_at: Option<chrono::DateTime<chrono::Utc>>,
        wake_on: Option<String>,
        /// For `flow.waitForAll`: the event types that have arrived so far,
        /// carried back into the cursor so a re-park remembers them.
        received: Vec<String>,
    },
    Terminal {
        status: RunStatus,
        code: Option<String>,
        error: Option<String>,
    },
}

/// Executes one node by its registry executor path. Value and Control nodes
/// are pure and run here; every effect-bearing node (actions, AI edges,
/// plugin nodes, conditions) crosses to core-api as the run's author.
async fn execute_node<E: EffectApi>(
    effects: &E,
    ctx: &RunContext,
    cursor: &WorkflowCursor,
    node: &WorkflowNode,
    invocation_key: &str,
) -> NodeExec {
    // Terminal nodes are decided before the registry so their parameters
    // read cleanly.
    match node.node_type.as_str() {
        FLOW_STOP => {
            return NodeExec::Terminal {
                status: RunStatus::Succeeded,
                code: None,
                error: None,
            }
        }
        FLOW_FAIL => {
            let reason = node
                .params
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("flow.fail");
            return NodeExec::Terminal {
                status: RunStatus::Failed,
                code: Some("flow_fail".into()),
                error: Some(reason.to_string()),
            };
        }
        FLOW_ABANDON => {
            let reason = node
                .params
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("flow.abandon");
            return NodeExec::Terminal {
                status: RunStatus::Abandoned,
                code: Some("flow_abandon".into()),
                error: Some(reason.to_string()),
            };
        }
        _ => {}
    }

    match workflow_document::executor_path(&node.node_type) {
        Some(ExecutorPath::Value) => value_node(ctx, cursor, node),
        Some(ExecutorPath::Control) => control_node(ctx, cursor, node),
        // Conditions are pure predicates over the run context, evaluated
        // HERE in the worker (Wave 43 lane 20, item B/C): the cursor holds
        // every upstream output, and the alternative — round-tripping to
        // core-api — would need the whole output set on the wire. The one
        // exception, `decision.matches`, reads recorded answers from the
        // database and is marked unimplemented in the catalogue, so it can
        // never be authored.
        Some(ExecutorPath::Condition) => condition_node(ctx, cursor, node),
        Some(ExecutorPath::DomainWrapper(_))
        | Some(ExecutorPath::DomainUpdate)
        | Some(ExecutorPath::DomainQuery)
        | Some(ExecutorPath::Ai(_))
        | Some(ExecutorPath::Plugin(_)) => {
            call_node(effects, ctx, cursor, node, invocation_key).await
        }
        Some(ExecutorPath::Trigger) => NodeExec::Failed {
            code: "trigger_in_body".into(),
            error: "a trigger node is a document entry, never a step".into(),
        },
        None => NodeExec::Failed {
            code: "unknown_node".into(),
            error: format!("unknown node type {:?}", node.node_type),
        },
    }
}

/// The pure value nodes: literal, reference, math, template.
fn value_node(ctx: &RunContext, cursor: &WorkflowCursor, node: &WorkflowNode) -> NodeExec {
    match node.node_type.as_str() {
        "value.literal" => NodeExec::Succeeded {
            output: json!({ "value": node.params.get("value").cloned().unwrap_or(Value::Null) }),
            edges: EdgeOutcome::All,
        },
        "value.reference" => {
            let target = node
                .params
                .get("node")
                .and_then(Value::as_str)
                .unwrap_or("");
            let path = node
                .params
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("");
            let resolved = match context_reference(ctx, cursor, target) {
                Some(root) => lookup_path_required(&root, path),
                None => match cursor.outputs.get(target) {
                    Some(out) => lookup_path_required(out, path),
                    None => Err(format!("value.reference: node {target:?} has not run yet")),
                },
            };
            match resolved {
                Ok(value) => NodeExec::Succeeded {
                    output: json!({ "value": value, "path": path }),
                    edges: EdgeOutcome::All,
                },
                Err(error) => NodeExec::Failed {
                    code: "reference_missing".into(),
                    error,
                },
            }
        }
        "value.math" => {
            let left = node.params.get("left").and_then(Value::as_f64);
            let right = node.params.get("right").and_then(Value::as_f64);
            let op = node.params.get("operator").and_then(Value::as_str);
            match (left, right, op) {
                (Some(l), Some(r), Some(op)) => match math(l, op, r) {
                    Some(v) => NodeExec::Succeeded {
                        output: json!({ "value": v }),
                        edges: EdgeOutcome::All,
                    },
                    None => NodeExec::Failed {
                        code: "math_error".into(),
                        error: format!("cannot apply {op}"),
                    },
                },
                _ => NodeExec::Failed {
                    code: "math_error".into(),
                    error: "left/operator/right must be numbers and a known operator".into(),
                },
            }
        }
        "value.template" => {
            let template = node
                .params
                .get("template")
                .and_then(Value::as_str)
                .unwrap_or("");
            let fields = node.params.get("fields").cloned().unwrap_or(json!({}));
            NodeExec::Succeeded {
                output: json!({ "text": render_template(template, &fields) }),
                edges: EdgeOutcome::All,
            }
        }
        other => NodeExec::Failed {
            code: "unknown_value_node".into(),
            error: format!("unknown value node {other:?}"),
        },
    }
}

/// The pure condition nodes (Wave 43 lane 20, items B and C). Each answers
/// ONE question about the run context and returns `{"matched": bool, …}` —
/// the key `flow.branch` reads. Nothing here writes and nothing crosses to
/// core-api: the cursor already holds every upstream output, so a predicate
/// is a pure function of the run context.
///
/// `decision.matches` is the one condition that needs recorded answers from
/// the database. It is marked unimplemented in the catalogue, so
/// `WorkflowDocument::validate` refuses a document that places it before a
/// run ever starts, and it falls to the default arm here.
fn condition_node(ctx: &RunContext, cursor: &WorkflowCursor, node: &WorkflowNode) -> NodeExec {
    let field = node
        .params
        .get("field")
        .and_then(Value::as_str)
        .unwrap_or("");
    let lhs = condition_value(ctx, cursor, field);
    let rhs = node.params.get("value").cloned().unwrap_or(Value::Null);
    let param_num = |key: &str| node.params.get(key).and_then(numeric);

    let matched = match node.node_type.as_str() {
        "condition.else" => true,
        "field.equals" => lhs == rhs,
        "field.notEquals" => lhs != rhs,
        "field.contains" => {
            let needle = node
                .params
                .get("needle")
                .and_then(Value::as_str)
                .unwrap_or("");
            value_to_text(&lhs)
                .to_lowercase()
                .contains(&needle.to_lowercase())
        }
        "field.isEmpty" => is_empty_value(&lhs),
        "number.gt" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(l, r)| l > r)
            .unwrap_or(false),
        "number.gte" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(l, r)| l >= r)
            .unwrap_or(false),
        "number.lt" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(l, r)| l < r)
            .unwrap_or(false),
        "number.lte" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(l, r)| l <= r)
            .unwrap_or(false),
        "number.between" => match (numeric(&lhs), param_num("min"), param_num("max")) {
            (Some(v), Some(min), Some(max)) => v >= min && v <= max,
            _ => false,
        },
        "date.isBefore" => {
            let bound = node
                .params
                .get("at")
                .cloned()
                .unwrap_or_else(|| rhs.clone());
            match (as_instant(&lhs), as_instant(&bound)) {
                (Some(l), Some(r)) => l < r,
                _ => false,
            }
        }
        "date.isAfter" => {
            let bound = node
                .params
                .get("at")
                .cloned()
                .unwrap_or_else(|| rhs.clone());
            match (as_instant(&lhs), as_instant(&bound)) {
                (Some(l), Some(r)) => l > r,
                _ => false,
            }
        }
        "date.withinLast" => {
            let window = node
                .params
                .get("window")
                .and_then(Value::as_str)
                .and_then(parse_duration)
                .unwrap_or(0);
            match as_instant(&lhs) {
                Some(l) => {
                    let now = chrono::Utc::now();
                    l <= now && now - l <= chrono::Duration::seconds(window)
                }
                None => false,
            }
        }
        "date.isOverdue" => match as_instant(&lhs) {
            Some(l) => l < chrono::Utc::now(),
            None => false,
        },
        "list.contains" => lhs
            .as_array()
            .map(|items| items.contains(&rhs))
            .unwrap_or(false),
        "list.length.gte" => {
            let want = node
                .params
                .get("length")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            lhs.as_array()
                .map(|items| items.len() as i64 >= want)
                .unwrap_or(false)
        }
        "list.isEmpty" => lhs
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(false),
        other => {
            return NodeExec::Failed {
                code: "condition_unimplemented".into(),
                error: format!("condition {other:?} has no worker evaluator"),
            }
        }
    };
    NodeExec::Succeeded {
        output: json!({ "matched": matched, "field": field }),
        edges: EdgeOutcome::All,
    }
}

/// Resolves a condition's `field` against the run context. The scope is
/// explicit so an author can always tell where a value came from:
///
/// * `event.<path>` — the triggering payload;
/// * `nodes.<id>.<path>` — an upstream node's recorded output;
/// * `<entity>.<path>` — a field of the triggering SUBJECT, where `<entity>`
///   is the event's entity (`ticket.priority` on a `ticket.created` run);
/// * anything else — a bare dotted path, read from the payload.
fn condition_value(ctx: &RunContext, cursor: &WorkflowCursor, field: &str) -> Value {
    if field.is_empty() {
        return Value::Null;
    }
    if let Some(rest) = field.strip_prefix("event.") {
        return lookup_path(&ctx.event, rest);
    }
    if let Some(rest) = field.strip_prefix("subject.") {
        return lookup_path(&ctx.subject, rest);
    }
    if let Some(rest) = field.strip_prefix("inputs.") {
        let key = rest.split('.').next().unwrap_or(rest);
        let root = ctx
            .inputs
            .get(key)
            .cloned()
            .or_else(|| cursor.inputs.get(key).cloned());
        return root
            .map(|v| {
                let tail = rest.strip_prefix(key).unwrap_or("").trim_start_matches('.');
                if tail.is_empty() {
                    v
                } else {
                    lookup_path(&v, tail)
                }
            })
            .unwrap_or(Value::Null);
    }
    if let Some(rest) = field.strip_prefix("nodes.") {
        let (id, path) = rest.split_once('.').unwrap_or((rest, ""));
        return cursor
            .outputs
            .get(id)
            .map(|out| lookup_path(out, path))
            .unwrap_or(Value::Null);
    }
    if let Some(rest) = field
        .strip_prefix("ticket.")
        .or_else(|| field.strip_prefix("client."))
    {
        let from_event = lookup_path(&ctx.event, rest);
        if !from_event.is_null() {
            return from_event;
        }
        return lookup_path(&ctx.subject, rest);
    }
    if let Some(entity) = ctx.event_entity.as_deref() {
        if let Some(rest) = field
            .strip_prefix(entity)
            .and_then(|rest| rest.strip_prefix('.'))
        {
            let from_event = lookup_path(&ctx.event, rest);
            if !from_event.is_null() {
                return from_event;
            }
            return lookup_path(&ctx.subject, rest);
        }
    }
    lookup_path(&ctx.event, field)
}

/// A JSON value as a float: numbers directly, numeric strings parsed.
fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// A JSON value as an RFC 3339 instant.
fn as_instant(value: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    let raw = value.as_str()?;
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

/// "Empty" for a field: absent/null, an empty string, an empty array or an
/// empty object. Mirrors what `field.isEmpty` and `list.isEmpty` describe.
fn is_empty_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// The control nodes that do not park: branch, switch, join, parallel,
/// errorHandler, retry. `flow.foreach` is handled in the async walk.
fn control_node(ctx: &RunContext, cursor: &WorkflowCursor, node: &WorkflowNode) -> NodeExec {
    match node.node_type.as_str() {
        FLOW_JOIN => {
            let mode = node
                .params
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("any");
            NodeExec::Succeeded {
                output: json!({ "joined": 1, "mode": mode }),
                edges: EdgeOutcome::All,
            }
        }
        FLOW_PARALLEL => {
            let branches = node
                .params
                .get("branches")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            NodeExec::Succeeded {
                output: json!({ "completed": 0, "failed": 0, "branches": branches }),
                edges: EdgeOutcome::All,
            }
        }
        "flow.errorHandler" => {
            let last = cursor.last_error.clone().unwrap_or_else(|| json!({}));
            NodeExec::Succeeded {
                output: json!({
                    "failedNode": last.get("failedNode").cloned().unwrap_or(Value::Null),
                    "errorClass": last.get("errorClass").cloned().unwrap_or(Value::Null),
                    "stepInput": last.get("stepInput").cloned().unwrap_or(Value::Null),
                }),
                edges: EdgeOutcome::All,
            }
        }
        "flow.retry" => NodeExec::Succeeded {
            output: json!({ "attempts": 1, "succeeded": true }),
            edges: EdgeOutcome::All,
        },
        FLOW_BRANCH => {
            let condition = node
                .params
                .get("condition")
                .and_then(Value::as_str)
                .unwrap_or("");
            let holds = cursor
                .outputs
                .get(condition)
                .and_then(|o| o.get("matched"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let label = if holds {
                node.params
                    .get("trueLabel")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_TRUE_LABEL)
            } else {
                node.params
                    .get("falseLabel")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_FALSE_LABEL)
            };
            NodeExec::Succeeded {
                output: json!({ "branch": label }),
                edges: EdgeOutcome::Labels(vec![label.to_string()]),
            }
        }
        FLOW_SWITCH => {
            let value = node
                .params
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("");
            let matched = cursor
                .outputs
                .get(value)
                .and_then(|o| o.get("value"))
                .cloned()
                .unwrap_or(Value::Null);
            let cases: Vec<String> = node
                .params
                .get("cases")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let case = matched
                .as_str()
                .map(str::to_string)
                .filter(|c| cases.contains(c));
            let default = node
                .params
                .get("defaultLabel")
                .and_then(Value::as_str)
                .map(str::to_string);
            match case.or(default) {
                Some(label) => NodeExec::Succeeded {
                    output: json!({ "case": label, "matched": true }),
                    edges: EdgeOutcome::Labels(vec![label]),
                },
                None => NodeExec::Failed {
                    code: "switch_unmatched".into(),
                    error: "no case matched and no defaultLabel edge".into(),
                },
            }
        }
        FLOW_FOREACH => NodeExec::Failed {
            code: "foreach_misrouted".into(),
            error: "flow.foreach runs in the async walk, not here".into(),
        },
        other if workflow_document::is_parking_node(other) => {
            parking_node(ctx, cursor, node, other)
        }
        other => NodeExec::Failed {
            code: "unknown_control_node".into(),
            error: format!("unknown control node {other:?}"),
        },
    }
}

/// One parking node. On FIRST entry the run parks; on resume the wait is
/// re-evaluated against the wake context.
fn parking_node(
    ctx: &RunContext,
    cursor: &WorkflowCursor,
    node: &WorkflowNode,
    node_type: &str,
) -> NodeExec {
    // Only the node that actually parked consumes this wake; a later
    // parking node in the same walk must park normally.
    if cursor.parked_node.as_deref() != Some(node.id.as_str()) {
        return park_decision(node, node_type);
    }
    // Resumed: was the wait satisfied? The event TYPE rides beside the
    // payload now (item A), so a wait still matches on the type.
    let event_type = ctx.event_type.as_deref();
    match node_type {
        FLOW_DELAY | FLOW_WAIT_UNTIL => {
            // A time wake always satisfies a pure time wait.
            NodeExec::Succeeded {
                output: json!({ "resumesAt": chrono::Utc::now().to_rfc3339() }),
                edges: EdgeOutcome::All,
            }
        }
        FLOW_WAIT_FOR => {
            let accepted = string_list(node, "eventTypes");
            match event_type {
                Some(t) if accepted.iter().any(|a| a == t) => NodeExec::Succeeded {
                    output: json!({ "matchedEventType": t, "expired": false, "event": ctx.event }),
                    edges: EdgeOutcome::All,
                },
                // A time wake with no matching event: the timeout expired.
                _ if ctx.event.is_null() => NodeExec::Succeeded {
                    output: json!({ "expired": true }),
                    edges: EdgeOutcome::All,
                },
                // A spurious wake: keep waiting.
                _ => park_decision(node, node_type),
            }
        }
        FLOW_WAIT_FOR_ALL => {
            let required = string_list(node, "eventTypes");
            let mut received = cursor.received.get(&node.id).cloned().unwrap_or_default();
            if let Some(t) = event_type {
                if required.iter().any(|r| r == t) {
                    received.insert(t.to_string());
                }
            }
            let complete = required.iter().all(|r| received.contains(r));
            if complete || ctx.event.is_null() {
                NodeExec::Succeeded {
                    output: json!({
                        "complete": complete,
                        "received": received.iter().cloned().collect::<Vec<_>>(),
                    }),
                    edges: EdgeOutcome::All,
                }
            } else {
                // Partial: re-park, carrying what has arrived.
                NodeExec::Parked {
                    wake_at: None,
                    wake_on: Some(required.join(",")),
                    received: received.iter().cloned().collect(),
                }
            }
        }
        FLOW_DEADLINE => {
            let accepted = string_list(node, "eventTypes");
            let matched = event_type
                .map(|t| accepted.iter().any(|a| a == t))
                .unwrap_or(false);
            if matched {
                NodeExec::Succeeded {
                    output: json!({ "outcome": "event", "matchedEventType": event_type, "expired": false }),
                    edges: EdgeOutcome::All,
                }
            } else {
                // The deadline expired. Honour onExpiry.
                let on_expiry = node
                    .params
                    .get("onExpiry")
                    .and_then(Value::as_str)
                    .unwrap_or("continue");
                match on_expiry {
                    "fail" => NodeExec::Terminal {
                        status: RunStatus::Failed,
                        code: Some("deadline_expired".into()),
                        error: Some("flow.deadline expired".into()),
                    },
                    "route" => NodeExec::Succeeded {
                        output: json!({ "outcome": "expired", "expired": true }),
                        edges: EdgeOutcome::Labels(vec![ERROR_LABEL.to_string()]),
                    },
                    _ => NodeExec::Succeeded {
                        output: json!({ "outcome": "expired", "expired": true }),
                        edges: EdgeOutcome::All,
                    },
                }
            }
        }
        FLOW_AWAIT_APPROVAL => {
            if ctx.event.is_null() {
                // The expiry, not a decision. Honour onExpiry in the same
                // three shapes `flow.deadline` uses — the old arm fired every
                // outgoing edge here, including the branch the gate guards.
                let on_expiry = node
                    .params
                    .get("onExpiry")
                    .and_then(Value::as_str)
                    .unwrap_or("continue");
                match on_expiry {
                    "fail" => NodeExec::Terminal {
                        status: RunStatus::Failed,
                        code: Some("approval_expired".into()),
                        error: Some("flow.awaitApproval expired without a decision".into()),
                    },
                    "route" => NodeExec::Succeeded {
                        output: json!({ "outcome": "expired", "expired": true }),
                        edges: EdgeOutcome::Labels(vec![ERROR_LABEL.to_string()]),
                    },
                    _ => NodeExec::Succeeded {
                        output: json!({ "outcome": "expired", "expired": true }),
                        edges: EdgeOutcome::All,
                    },
                }
            } else {
                // Only an approving decision reaches here: `process_resume`
                // refuses to continue a run whose wake does not name this
                // gate's bounded approval, come from an entitled principal and
                // carry the approving outcome. So the arm records the decision
                // it was handed rather than re-deciding it.
                NodeExec::Succeeded {
                    output: json!({
                        "outcome": "approved",
                        "approverId": ctx.event.get("approved_by").cloned().unwrap_or(Value::Null),
                        "proposalId": cursor.approvals.get(&node.id).cloned(),
                    }),
                    edges: EdgeOutcome::All,
                }
            }
        }
        _ => NodeExec::Failed {
            code: "unknown_park".into(),
            error: format!("unknown parking node {node_type:?}"),
        },
    }
}

/// The wake coordinates a FIRST entry to a parking node records.
fn park_decision(node: &WorkflowNode, node_type: &str) -> NodeExec {
    let now = chrono::Utc::now();
    match node_type {
        FLOW_DELAY => {
            let duration = node
                .params
                .get("duration")
                .and_then(Value::as_str)
                .unwrap_or("");
            match parse_duration(duration) {
                Some(secs) => NodeExec::Parked {
                    wake_at: Some(now + chrono::Duration::seconds(secs)),
                    wake_on: None,
                    received: vec![],
                },
                None => NodeExec::Failed {
                    code: "bad_duration".into(),
                    error: format!("cannot read duration {duration:?}"),
                },
            }
        }
        FLOW_WAIT_UNTIL => {
            let at = node.params.get("at").and_then(Value::as_str).unwrap_or("");
            match chrono::DateTime::parse_from_rfc3339(at) {
                Ok(when) => NodeExec::Parked {
                    wake_at: Some(when.with_timezone(&chrono::Utc)),
                    wake_on: None,
                    received: vec![],
                },
                Err(_) => NodeExec::Failed {
                    code: "bad_instant".into(),
                    error: format!("`at` is not an RFC3339 instant: {at:?}"),
                },
            }
        }
        FLOW_WAIT_FOR => {
            let accepted = string_list(node, "eventTypes");
            let wake_at =
                string_duration(node, "timeout").map(|s| now + chrono::Duration::seconds(s));
            NodeExec::Parked {
                wake_at,
                wake_on: Some(accepted.join(",")),
                received: vec![],
            }
        }
        FLOW_WAIT_FOR_ALL => {
            let accepted = string_list(node, "eventTypes");
            let wake_at =
                string_duration(node, "timeout").map(|s| now + chrono::Duration::seconds(s));
            NodeExec::Parked {
                wake_at,
                wake_on: Some(accepted.join(",")),
                received: vec![],
            }
        }
        FLOW_DEADLINE => {
            let accepted = string_list(node, "eventTypes");
            let wake_at = node
                .params
                .get("until")
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&chrono::Utc));
            NodeExec::Parked {
                wake_at,
                wake_on: Some(accepted.join(",")),
                received: vec![],
            }
        }
        "flow.awaitApproval" => {
            // The gate cannot be parked without an expiry: a run waiting on a
            // decision that never comes is a run nobody can find again, which
            // is why the catalogue requires `timeout` and `onExpiry`.
            let Some(wake_at) =
                string_duration(node, "timeout").map(|s| now + chrono::Duration::seconds(s))
            else {
                return NodeExec::Failed {
                    code: "gate_without_expiry".into(),
                    error: "flow.awaitApproval needs a parseable `timeout`".into(),
                };
            };
            NodeExec::Parked {
                wake_at: Some(wake_at),
                // The wake list is built from the lifecycle constants, never
                // spelled out: the literal this used to carry
                // (`agent_proposal.decided`) named an event no producer emits,
                // so the gate could only ever be released by its expiry.
                wake_on: Some(workflow_approvals::decision_wake()),
                received: vec![],
            }
        }
        _ => NodeExec::Failed {
            code: "unknown_park".into(),
            error: format!("unknown parking node {node_type:?}"),
        },
    }
}

/// Calls core-api's org-scoped node endpoint for one effect-bearing node.
async fn call_node<E: EffectApi>(
    effects: &E,
    ctx: &RunContext,
    _cursor: &WorkflowCursor,
    node: &WorkflowNode,
    invocation_key: &str,
) -> NodeExec {
    // A node acts for the run's author. `RunContext` cannot be built without
    // one — start and resume refuse a document with no author — so a nil id
    // here is an upstream bug. The worker refuses the node rather than send
    // the seam a call that names nobody: the seam refuses that too, but the
    // ledger then blames the request instead of the run it belongs to.
    if ctx.actor_user_id == uuid::Uuid::nil() {
        return NodeExec::Failed {
            code: "no_principal".into(),
            error: "the run names no author to act for; refusing the node".into(),
        };
    }
    // Params were resolved before dispatch (run_one_node), including every
    // `$ref` across event/subject/inputs/node outputs.
    let params = node.params.clone();
    let body = json!({
        "org_id": ctx.org_id,
        // On whose behalf this node runs. The seam resolves it as a full
        // principal and applies that principal's permissions before any arm
        // can write (Wave 56 lane `p56-workflow-seam`).
        "actor_user_id": ctx.actor_user_id,
        "node_id": node.node_type,
        "params": params,
        "context": {
            "node_id": node.id,
            "node_key": invocation_key,
            "call_scope": ctx.call_scope,
            "event": ctx.event,
            "event_type": ctx.event_type,
            "run_id": ctx.run_id,
            "subject": ctx.subject,
            "subject_kind": ctx.subject_kind.map(|k| k.as_str()),
            "subject_id": ctx.subject_id,
            "inputs": Value::Object(
                ctx.inputs.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            ),
        },
    });
    let (outcome, response) = effects.post_json(NODE_ENDPOINT, body).await;
    match outcome {
        EffectOutcome::Applied => {
            let output = response.get("output").cloned().unwrap_or(Value::Null);
            NodeExec::Succeeded {
                output,
                edges: EdgeOutcome::All,
            }
        }
        EffectOutcome::Rejected => {
            // A 4xx is a typed, permanent node refusal (an unsupported
            // operation, a missing entity, a permission or board denial). For
            // an AI node the typed refusal reason becomes the step's error
            // code so a template can route on it deterministically.
            let reason = response
                .get("error")
                .and_then(|e| e.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or("node_refused");
            let is_ai = matches!(
                workflow_document::executor_path(&node.node_type),
                Some(node_registry::ExecutorPath::Ai(_))
            );
            NodeExec::Failed {
                code: if is_ai {
                    reason.to_string()
                } else {
                    "node_refused".to_string()
                },
                error: refusal_detail(&response),
            }
        }
        EffectOutcome::Transient => NodeExec::Failed {
            code: "node_unreachable".into(),
            error: "core-api unreachable while executing a node".into(),
        },
    }
}

/// The refusal's own words, out of the typed error envelope
/// (`{"error": {"code": 403, "reason": "forbidden", "message": "…"}}`).
///
/// The message is where a permission or board denial names the gate it
/// failed (`forbidden: the run's author is no longer active`, a board-role
/// refusal, a missing grant). The step ledger records this string, so an
/// operator reads why a node stopped instead of the placeholder that used to
/// be recorded for every refusal.
fn refusal_detail(response: &Value) -> String {
    response
        .get("error")
        .and_then(|error| {
            error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
        })
        .unwrap_or("node refused by core-api")
        .to_string()
}

// ---------------------------------------------------------------------------
// small pure helpers
// ---------------------------------------------------------------------------

/// Resolves a context namespace root for `value.reference`.
fn context_reference(ctx: &RunContext, cursor: &WorkflowCursor, target: &str) -> Option<Value> {
    match target {
        "event" => Some(ctx.event.clone()),
        "subject" => Some(ctx.subject.clone()),
        "inputs" => Some(Value::Object(
            ctx.inputs
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )),
        "nodes" => Some(Value::Object(
            cursor
                .outputs
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )),
        _ => None,
    }
}

/// Resolves every value reference (`$ref`) in one node's params against the
/// run context (event, subject, typed inputs, or an upstream node output).
/// A missing target or missing path is a typed failure, never a silent null.
fn resolve_params(
    ctx: &RunContext,
    cursor: &WorkflowCursor,
    params: &Value,
) -> Result<Value, String> {
    if node_registry::is_param_ref(params) {
        let parsed = node_registry::parse_param_ref(params)
            .map_err(|e| format!("malformed value reference: {e}"))?
            .ok_or_else(|| "malformed value reference".to_string())?;
        return match parsed {
            ParamRef::Node { node, path } => {
                let output = cursor
                    .outputs
                    .get(node)
                    .ok_or_else(|| format!("value reference to {node:?}, which has not run yet"))?;
                lookup_path_required(output, path)
            }
            ParamRef::Inputs { path } => {
                let key = path.split('.').next().unwrap_or(path);
                let root = ctx
                    .inputs
                    .get(key)
                    .cloned()
                    .or_else(|| cursor.inputs.get(key).cloned())
                    .ok_or_else(|| format!("value reference to input {key:?}, which is not set"))?;
                let tail = path.strip_prefix(key).unwrap_or("").trim_start_matches('.');
                if tail.is_empty() {
                    Ok(root)
                } else {
                    lookup_path_required(&root, tail)
                }
            }
            ParamRef::Event { path } => lookup_path_required(&ctx.event, path)
                .map_err(|_| format!("event reference {path:?} is missing from the payload")),
            ParamRef::Subject { path } => lookup_path_required(&ctx.subject, path)
                .map_err(|_| format!("subject reference {path:?} is missing")),
        };
    }
    match params {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, value) in map {
                out.insert(key.clone(), resolve_params(ctx, cursor, value)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_params(ctx, cursor, item)?);
            }
            Ok(Value::Array(out))
        }
        other => Ok(other.clone()),
    }
}

/// Dotted-path lookup that fails typed when a segment is absent. Used by
/// `$ref` and `value.reference`; `lookup_path` stays the permissive helper
/// for condition predicates over optional fields.
fn lookup_path_required(value: &Value, path: &str) -> Result<Value, String> {
    let mut current = value;
    for segment in path.split('.').filter(|s| !s.is_empty()) {
        match current.get(segment) {
            Some(next) => current = next,
            None => return Err(format!("reference path {path:?} has no field {segment:?}")),
        }
    }
    Ok(current.clone())
}

/// Reads a dotted path out of a JSON value. An absent path is `Null`.
fn lookup_path(value: &Value, path: &str) -> Value {
    let mut current = value;
    for segment in path.split('.').filter(|s| !s.is_empty()) {
        match current.get(segment) {
            Some(next) => current = next,
            None => return Value::Null,
        }
    }
    current.clone()
}

/// Closed arithmetic: `+ - * /`. Division by zero is `None`.
fn math(left: f64, op: &str, right: f64) -> Option<f64> {
    match op {
        "+" => Some(left + right),
        "-" => Some(left - right),
        "*" => Some(left * right),
        "/" if right != 0.0 => Some(left / right),
        _ => None,
    }
}

/// Closed substitution: `{name}` is replaced by `fields[name]`. Unmatched
/// braces are left as literal text, so a template can never execute.
fn render_template(template: &str, fields: &Value) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < template.len() {
        if bytes[i] == b'{' {
            if let Some(close) = template[i + 1..].find('}') {
                let name = &template[i + 1..i + 1 + close];
                if !name.is_empty() && !name.contains('{') {
                    let replacement = fields
                        .get(name)
                        .map(value_to_text)
                        .unwrap_or_else(|| format!("{{{name}}}"));
                    out.push_str(&replacement);
                    i = i + 1 + close + 1;
                    continue;
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn value_to_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Reads a string-array param (empty when absent).
fn string_list(node: &WorkflowNode, key: &str) -> Vec<String> {
    node.params
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Reads a duration-string param (e.g. `timeout: "4h"`) as seconds.
fn string_duration(node: &WorkflowNode, key: &str) -> Option<i64> {
    node.params
        .get(key)
        .and_then(Value::as_str)
        .and_then(parse_duration)
}

/// Parses `90s`, `10m`, `4h`, `2d`. A bare number is seconds.
fn parse_duration(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (digits, unit) = raw.split_at(raw.len() - 1);
    if let Ok(number) = raw.parse::<i64>() {
        // No unit: seconds.
        return Some(number);
    }
    let number: i64 = digits.parse().ok()?;
    match unit {
        "s" => Some(number),
        "m" => Some(number * 60),
        "h" => Some(number * 3_600),
        "d" => Some(number * 86_400),
        _ => None,
    }
}

/// The items a `flow.foreach` iterates: the collection node's output under
/// `items`, else `value`, else the output itself when it is an array.
fn collection_items(output: &Value) -> Vec<Value> {
    if let Some(items) = output.get("items").and_then(Value::as_array) {
        return items.clone();
    }
    if let Some(items) = output.get("value").and_then(Value::as_array) {
        return items.clone();
    }
    output.as_array().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn duration_parsing_covers_the_units() {
        assert_eq!(parse_duration("90"), Some(90));
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("10m"), Some(600));
        assert_eq!(parse_duration("4h"), Some(14_400));
        assert_eq!(parse_duration("2d"), Some(172_800));
        assert_eq!(parse_duration("nope"), None);
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("4w"), None);
    }

    #[test]
    fn reference_lookup_walks_dotted_paths() {
        let value = json!({ "a": { "b": { "c": 7 } } });
        assert_eq!(lookup_path(&value, "a.b.c"), json!(7));
        assert_eq!(lookup_path(&value, "a.missing"), Value::Null);
        assert_eq!(lookup_path(&value, ""), value);
    }

    #[test]
    fn math_is_a_closed_operator_set() {
        assert_eq!(math(4.0, "+", 2.0), Some(6.0));
        assert_eq!(math(4.0, "-", 2.0), Some(2.0));
        assert_eq!(math(4.0, "*", 2.0), Some(8.0));
        assert_eq!(math(4.0, "/", 2.0), Some(2.0));
        assert_eq!(math(4.0, "/", 0.0), None);
        assert_eq!(math(4.0, "^", 2.0), None);
    }

    #[test]
    fn template_substitutes_named_fields_only() {
        let fields = json!({ "name": "Ada", "count": 3 });
        assert_eq!(render_template("Hi {name} x{count}", &fields), "Hi Ada x3");
        // A field with no entry is left literal — no evaluation.
        assert_eq!(render_template("Hi {missing}", &fields), "Hi {missing}");
        // A nested brace never opens an expression.
        assert_eq!(render_template("{{name}}", &fields), "{Ada}");
    }

    #[test]
    fn collection_items_reads_the_common_shapes() {
        assert_eq!(
            collection_items(&json!({"items": [1, 2]})),
            vec![json!(1), json!(2)]
        );
        assert_eq!(collection_items(&json!({"value": [3]})), vec![json!(3)]);
        assert_eq!(collection_items(&json!([4, 5])), vec![json!(4), json!(5)]);
        assert!(collection_items(&json!({"other": true})).is_empty());
    }

    #[test]
    fn park_decisions_read_the_right_wake_coordinates() {
        // flow.delay → a wake-at, no event.
        let delay = WorkflowNode {
            id: "d".into(),
            node_type: FLOW_DELAY.into(),
            params: json!({ "duration": "4h" }),
        };
        match park_decision(&delay, FLOW_DELAY) {
            NodeExec::Parked {
                wake_at, wake_on, ..
            } => {
                assert!(wake_at.is_some());
                assert!(wake_on.is_none());
            }
            _ => panic!("delay parks"),
        }
        // flow.waitFor → an event wake (comma list), no time when no timeout.
        let wait = WorkflowNode {
            id: "w".into(),
            node_type: FLOW_WAIT_FOR.into(),
            params: json!({ "eventTypes": ["a.b", "c.d"] }),
        };
        match park_decision(&wait, FLOW_WAIT_FOR) {
            NodeExec::Parked {
                wake_at, wake_on, ..
            } => {
                assert!(wake_at.is_none());
                assert_eq!(wake_on.as_deref(), Some("a.b,c.d"));
            }
            _ => panic!("waitFor parks on an event"),
        }
        // flow.awaitApproval → the two lifecycle decisions AND an expiry, from
        // the constants rather than a spelled-out event this build never emits.
        let gate = WorkflowNode {
            id: "g".into(),
            node_type: FLOW_AWAIT_APPROVAL.into(),
            params: json!({
                "approvers": ["technician"],
                "timeout": "2h",
                "onExpiry": "fail"
            }),
        };
        match park_decision(&gate, FLOW_AWAIT_APPROVAL) {
            NodeExec::Parked {
                wake_at, wake_on, ..
            } => {
                assert!(wake_at.is_some(), "a gate always carries its expiry");
                assert_eq!(
                    wake_on,
                    Some(workflow_approvals::decision_wake()),
                    "the wake is the lifecycle's own decision events"
                );
            }
            _ => panic!("awaitApproval parks on a decision"),
        }
        // A gate with no parseable expiry is refused rather than parked.
        let gate_without_expiry = WorkflowNode {
            id: "g".into(),
            node_type: FLOW_AWAIT_APPROVAL.into(),
            params: json!({ "approvers": ["technician"], "onExpiry": "fail" }),
        };
        match park_decision(&gate_without_expiry, FLOW_AWAIT_APPROVAL) {
            NodeExec::Failed { code, .. } => assert_eq!(code, "gate_without_expiry"),
            _ => panic!("a gate with no expiry fails"),
        }
    }

    #[test]
    fn a_resumed_gate_reads_the_decision_and_honours_its_expiry() {
        let gate = WorkflowNode {
            id: "g".into(),
            node_type: FLOW_AWAIT_APPROVAL.into(),
            params: json!({
                "approvers": ["technician"],
                "timeout": "2h",
                "onExpiry": "fail"
            }),
        };
        let mut cursor = WorkflowCursor::start();
        cursor
            .approvals
            .insert("g".to_string(), uuid::Uuid::nil().to_string());
        // A decision that reached this arm was admitted by `gate_verdict`, so
        // the arm records what it was handed: the approving outcome, the
        // approver and the row that was decided.
        let mut decided = test_ctx(
            json!({ "proposal_id": uuid::Uuid::nil(), "approved_by": uuid::Uuid::nil() }),
            None,
        );
        cursor.parked_node = Some("g".into());
        decided.event_type = Some(core_domain::events::types::AGENT_PROPOSAL_APPROVED.into());
        match parking_node(&decided, &cursor, &gate, FLOW_AWAIT_APPROVAL) {
            NodeExec::Succeeded { output, edges } => {
                assert_eq!(output["outcome"], json!("approved"));
                assert_eq!(
                    output["proposalId"],
                    json!(uuid::Uuid::nil().to_string()),
                    "the output names the gate's own approval row"
                );
                assert!(matches!(edges, EdgeOutcome::All));
            }
            _ => panic!("an admitted decision releases the gate"),
        }
        // The expiry: a null event is the timeout, and `onExpiry: fail` ends
        // the run instead of firing the branch the gate guards.
        let mut expired = test_ctx(Value::Null, None);
        expired.event_type = None;
        match parking_node(&expired, &cursor, &gate, FLOW_AWAIT_APPROVAL) {
            NodeExec::Terminal { status, code, .. } => {
                assert_eq!(status, RunStatus::Failed);
                assert_eq!(code.as_deref(), Some("approval_expired"));
            }
            _ => panic!("onExpiry fail is terminal"),
        }
        // `onExpiry: route` takes the error arm only.
        let routing = WorkflowNode {
            params: json!({
                "approvers": ["technician"],
                "timeout": "2h",
                "onExpiry": "route"
            }),
            ..gate.clone()
        };
        match parking_node(&expired, &cursor, &routing, FLOW_AWAIT_APPROVAL) {
            NodeExec::Succeeded { output, edges } => {
                assert_eq!(output["outcome"], json!("expired"));
                match edges {
                    EdgeOutcome::Labels(labels) => {
                        assert_eq!(labels, vec![ERROR_LABEL.to_string()])
                    }
                    _ => panic!("route takes the error arm"),
                }
            }
            _ => panic!("onExpiry route succeeds down the error arm"),
        }
        // `onExpiry: continue` (the default) fires the ordinary edges.
        let continuing = WorkflowNode {
            params: json!({
                "approvers": ["technician"],
                "timeout": "2h",
                "onExpiry": "continue"
            }),
            ..gate
        };
        match parking_node(&expired, &cursor, &continuing, FLOW_AWAIT_APPROVAL) {
            NodeExec::Succeeded { edges, .. } => assert!(matches!(edges, EdgeOutcome::All)),
            _ => panic!("onExpiry continue succeeds"),
        }
    }

    #[test]
    fn every_executable_node_has_a_worker_executor_path_and_test() {
        // Coverage contract (issue #525): the catalogue's executable flag is
        // a promise the worker can run the node. Each executable node must
        // route to one of: the core-api seam (Action/Decision), a pure worker
        // evaluator (Value/Condition), a control handler (including the
        // async/re-entry nodes), a trigger entry, or a dedicated handler
        // (`decision.matches`, `human.task`). A new executable node with no
        // path here fails this test before it can be saved by an author.
        const SEAM: &[&str] = &[
            "ticket.transition",
            "ticket.assign",
            "ticket.setPriority",
            "ticket.update",
            "ticket.comment",
            "ticket.internalNote",
            "ticket.setTags",
            "ticket.addChecklistItem",
            "ticket.moveToBoard",
            "ticket.applySla",
            "ticket.verifyFirstResponse",
            "notification.send",
            "plugin.action",
            "decision.ask",
            "ai.completion",
            "ai.transcription",
            "client.create",
            "asset.create",
            "contact.create",
            "site.create",
            "email.send",
            "csat.request",
            "ticket.sendConfirmation",
            "project.create",
            "projectTask.create",
            "projectTask.assign",
            "user.disable",
            "portalUser.disable",
            "apiKey.revokeOwned",
            "user.offboardingInventory",
            "user.onboardingStatus",
            "user.reassignOpenWork",
            "secret.revokeOwnedShares",
            "backupVerification.open",
            "backupVerification.record",
        ];
        const VALUE: &[&str] = &[
            "value.literal",
            "value.reference",
            "value.math",
            "value.template",
        ];
        const CONDITION_SPECIAL: &[&str] = &["decision.matches"];
        const CONTROL_SPECIAL: &[&str] =
            &[FLOW_STOP, FLOW_FAIL, FLOW_ABANDON, FLOW_FOREACH, HUMAN_TASK];
        let ctx = test_ctx(json!({"x": 1}), None);
        let cursor = WorkflowCursor::start();
        for node in node_registry::all() {
            if !node.executable {
                continue;
            }
            let dummy = WorkflowNode {
                id: "n".into(),
                node_type: node.id.to_string(),
                params: json!({}),
            };
            match node.family {
                node_registry::NodeFamily::Trigger => {}
                node_registry::NodeFamily::Action | node_registry::NodeFamily::Decision => {
                    assert!(
                        SEAM.contains(&node.id),
                        "executable {} has no worker→seam executor path or test",
                        node.id
                    );
                }
                node_registry::NodeFamily::Value => {
                    assert!(VALUE.contains(&node.id), "uncovered value node {}", node.id);
                    if let NodeExec::Failed { code, .. } = value_node(&ctx, &cursor, &dummy) {
                        assert_ne!(
                            code, "unknown_value_node",
                            "value node {} is dispatched but not implemented",
                            node.id
                        );
                    }
                }
                node_registry::NodeFamily::Condition => {
                    if CONDITION_SPECIAL.contains(&node.id) {
                        continue;
                    }
                    if let NodeExec::Failed { code, .. } = condition_node(&ctx, &cursor, &dummy) {
                        assert_ne!(
                            code, "condition_unimplemented",
                            "condition {} is dispatched but not implemented",
                            node.id
                        );
                    }
                }
                node_registry::NodeFamily::Control => {
                    if CONTROL_SPECIAL.contains(&node.id) {
                        continue;
                    }
                    if let NodeExec::Failed { code, .. } = control_node(&ctx, &cursor, &dummy) {
                        assert_ne!(
                            code, "unknown_control_node",
                            "control node {} is dispatched but not implemented",
                            node.id
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_bad_delay_duration_is_a_typed_failure() {
        let delay = WorkflowNode {
            id: "d".into(),
            node_type: FLOW_DELAY.into(),
            params: json!({ "duration": "soon" }),
        };
        match park_decision(&delay, FLOW_DELAY) {
            NodeExec::Failed { code, .. } => assert_eq!(code, "bad_duration"),
            _ => panic!("a bad duration fails"),
        }
    }

    fn test_ctx(event: Value, entity: Option<&str>) -> RunContext {
        RunContext {
            org_id: uuid::Uuid::nil(),
            run_id: uuid::Uuid::nil(),
            call_scope: "test".into(),
            rule_id: None,
            actor_user_id: uuid::Uuid::nil(),
            event,
            event_type: Some("ticket.created".into()),
            event_entity: entity.map(str::to_string),
            starter_user_id: None,
            subject_kind: None,
            subject_id: None,
            subject: Value::Object(Default::default()),
            subject_owner_id: None,
            inputs: Default::default(),
        }
    }

    fn succeeded_matched(exec: NodeExec) -> bool {
        match exec {
            NodeExec::Succeeded { output, .. } => output
                .get("matched")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            _ => panic!("a condition succeeds"),
        }
    }

    #[test]
    fn conditions_read_the_subject_the_payload_and_upstream_outputs() {
        // `ticket.priority` resolves against the triggering SUBJECT (the
        // event's entity), which is the shape item A made reachable.
        let ctx = test_ctx(
            json!({ "ticket_id": "t", "priority": "p1" }),
            Some("ticket"),
        );
        let cursor = WorkflowCursor::start();
        let node = WorkflowNode {
            id: "c".into(),
            node_type: "field.equals".into(),
            params: json!({ "field": "ticket.priority", "value": "p1" }),
        };
        assert!(succeeded_matched(condition_node(&ctx, &cursor, &node)));

        // A bare path reads the payload, and `event.` is an explicit root.
        let node = WorkflowNode {
            id: "c".into(),
            node_type: "field.isEmpty".into(),
            params: json!({ "field": "event.missing" }),
        };
        assert!(succeeded_matched(condition_node(&ctx, &cursor, &node)));

        // `nodes.<id>.<path>` reads an upstream node's recorded output.
        let mut cursor = WorkflowCursor::start();
        cursor.record_node("check", json!({ "matched": false }));
        let node = WorkflowNode {
            id: "c".into(),
            node_type: "field.equals".into(),
            params: json!({ "field": "nodes.check.matched", "value": false }),
        };
        assert!(succeeded_matched(condition_node(&ctx, &cursor, &node)));
    }

    #[test]
    fn numeric_and_list_conditions_compare_as_declared() {
        let ctx = test_ctx(json!({ "hours": 5, "tags": ["a", "b"], "empty": [] }), None);
        let cursor = WorkflowCursor::start();
        let gt = WorkflowNode {
            id: "n".into(),
            node_type: "number.gt".into(),
            params: json!({ "field": "hours", "value": 4 }),
        };
        assert!(succeeded_matched(condition_node(&ctx, &cursor, &gt)));
        let between = WorkflowNode {
            id: "n".into(),
            node_type: "number.between".into(),
            params: json!({ "field": "hours", "min": 6, "max": 9 }),
        };
        assert!(!succeeded_matched(condition_node(&ctx, &cursor, &between)));
        let contains = WorkflowNode {
            id: "l".into(),
            node_type: "list.contains".into(),
            params: json!({ "field": "tags", "value": "b" }),
        };
        assert!(succeeded_matched(condition_node(&ctx, &cursor, &contains)));
        let empty = WorkflowNode {
            id: "l".into(),
            node_type: "list.isEmpty".into(),
            params: json!({ "field": "empty" }),
        };
        assert!(succeeded_matched(condition_node(&ctx, &cursor, &empty)));
    }

    #[test]
    fn flow_branch_reads_the_matched_key_conditions_write() {
        // Item B: the branch arm read `outputs[cond]["holds"]` while every
        // condition declares `matched`, so every branch took the false arm.
        let ctx = test_ctx(json!({}), None);
        let mut cursor = WorkflowCursor::start();
        cursor.record_node("c1", json!({ "matched": true }));
        let branch = WorkflowNode {
            id: "b".into(),
            node_type: FLOW_BRANCH.into(),
            params: json!({ "condition": "c1" }),
        };
        match control_node(&ctx, &cursor, &branch) {
            NodeExec::Succeeded { edges, .. } => match edges {
                EdgeOutcome::Labels(labels) => {
                    assert_eq!(labels, vec![DEFAULT_TRUE_LABEL.to_string()])
                }
                _ => panic!("a branch fires one labelled edge"),
            },
            _ => panic!("a branch succeeds"),
        }
    }

    #[test]
    fn value_references_resolve_against_recorded_outputs() {
        // Item F: capture's output feeds the next step's uuid slot.
        let mut cursor = WorkflowCursor::start();
        cursor.record_node(
            "capture",
            json!({ "signOffId": "abc", "nested": { "x": 2 } }),
        );
        let params = json!({
            "attachmentId": { "$ref": { "node": "capture", "path": "signOffId" } },
            "nested": { "$ref": { "node": "capture", "path": "nested.x" } },
            "keep": "literal"
        });
        let ctx = test_ctx(json!({}), None);
        let resolved = resolve_params(&ctx, &cursor, &params).expect("refs resolve");
        assert_eq!(resolved["attachmentId"], json!("abc"));
        assert_eq!(resolved["nested"], json!(2));
        assert_eq!(resolved["keep"], json!("literal"));

        // A ref to a node that has not run is a typed error, not a null.
        let missing = resolve_params(
            &ctx,
            &cursor,
            &json!({ "$ref": { "node": "nope", "path": "" } }),
        );
        assert!(missing.is_err());
    }

    // --- the seam call carries a principal (Wave 56 `p56-workflow-seam`) ---

    /// Records each seam call and answers with a canned outcome, so a case
    /// can prove what crossed the seam without a socket.
    struct RecordingEffects {
        calls: std::sync::Mutex<Vec<(&'static str, Value)>>,
        outcome: EffectOutcome,
        response: Value,
    }

    impl RecordingEffects {
        fn answered(outcome: EffectOutcome, response: Value) -> Self {
            Self {
                calls: std::sync::Mutex::new(vec![]),
                outcome,
                response,
            }
        }
    }

    impl EffectApi for RecordingEffects {
        async fn post(&self, path: &'static str, body: Value) -> EffectOutcome {
            self.calls.lock().unwrap().push((path, body));
            self.outcome
        }

        async fn post_json(&self, path: &'static str, body: Value) -> (EffectOutcome, Value) {
            self.calls.lock().unwrap().push((path, body));
            (self.outcome, self.response.clone())
        }
    }

    fn effect_node() -> WorkflowNode {
        WorkflowNode {
            id: "n".into(),
            node_type: "ticket.update".into(),
            params: json!({ "fields": { "title": "Updated by workflow" } }),
        }
    }

    #[tokio::test]
    async fn a_node_with_no_principal_is_refused_before_the_call() {
        // `RunContext` refuses a document with no author, so this is the belt
        // to that braces: even a nil author never reaches the seam.
        let effects = RecordingEffects::answered(EffectOutcome::Applied, json!({ "output": {} }));
        let ctx = test_ctx(json!({}), None);
        match call_node(
            &effects,
            &ctx,
            &WorkflowCursor::start(),
            &effect_node(),
            "effect",
        )
        .await
        {
            NodeExec::Failed { code, .. } => assert_eq!(code, "no_principal"),
            _ => panic!("a node that acts for nobody fails"),
        }
        assert!(
            effects.calls.lock().unwrap().is_empty(),
            "no call crosses the seam without a principal"
        );
    }

    #[tokio::test]
    async fn a_node_body_names_the_run_author() {
        let author = uuid::Uuid::now_v7();
        let effects = RecordingEffects::answered(
            EffectOutcome::Applied,
            json!({ "output": { "ticketId": "t" } }),
        );
        let mut ctx = test_ctx(json!({ "ticket_id": "t" }), Some("ticket"));
        ctx.actor_user_id = author;
        match call_node(
            &effects,
            &ctx,
            &WorkflowCursor::start(),
            &effect_node(),
            "effect",
        )
        .await
        {
            NodeExec::Succeeded { .. } => {}
            _ => panic!("an applied node succeeds"),
        }
        let calls = effects.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "one seam call per node");
        assert_eq!(calls[0].0, NODE_ENDPOINT);
        assert_eq!(
            calls[0].1["actor_user_id"],
            json!(author),
            "the request says on whose behalf the node runs"
        );
        assert_eq!(calls[0].1["node_id"], json!("ticket.update"));
    }

    #[tokio::test]
    async fn a_refusal_records_the_gate_that_refused_it() {
        // The typed envelope's message is what names a permission or board
        // denial; the step ledger keeps it, so the run is not a bare
        // "node_refused" with no reason.
        let detail = "forbidden: the run's author is no longer active";
        let effects = RecordingEffects::answered(
            EffectOutcome::Rejected,
            json!({ "error": { "code": 403, "reason": "forbidden", "message": detail } }),
        );
        let mut ctx = test_ctx(json!({}), None);
        ctx.actor_user_id = uuid::Uuid::now_v7();
        match call_node(
            &effects,
            &ctx,
            &WorkflowCursor::start(),
            &effect_node(),
            "effect",
        )
        .await
        {
            NodeExec::Failed { code, error } => {
                assert_eq!(code, "node_refused");
                assert_eq!(error, detail);
            }
            _ => panic!("a refusal is a failed step"),
        }
        // A body with no envelope still answers with a stable phrase.
        assert_eq!(refusal_detail(&json!({})), "node refused by core-api");
    }

    // --- Wave 56: the run-time authority re-check (p56-node-authority) -----

    fn matrix(
        module: core_domain::policy::Module,
        action: core_domain::policy::Action,
    ) -> Permission {
        Permission::Matrix { module, action }
    }

    fn role_with(permissions: Vec<Permission>) -> core_domain::entities::Role {
        let org_id = uuid::Uuid::now_v7();
        core_domain::entities::Role {
            id: uuid::Uuid::now_v7(),
            org_id,
            name: "workflow author".to_string(),
            builtin: None,
            permissions,
            is_system: false,
        }
    }

    /// A published graph that writes a ticket, which is the shape the audit
    /// record is about: the author picked a node kind that carries a module's
    /// write authority.
    fn published_ticket_graph() -> WorkflowDocument {
        WorkflowDocument::parse(&json!({
            "version": core_domain::workflow_document::DOCUMENT_VERSION,
            "nodes": [
                { "id": "a", "node_type": "ticket.update", "params": { "fields": { "priority": "p2" } } },
                { "id": "z", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [{ "from": "a", "to": "z" }]
        }))
        .expect("the document is legal")
    }

    #[test]
    fn a_run_refuses_a_graph_whose_author_lost_the_authority() {
        let doc = published_ticket_graph();
        let author = uuid::Uuid::now_v7();
        let org = OrgNodePolicy::defaults();

        // Publish day: the author held the ticket write grant.
        let at_publish = permissions_of_roles(&[role_with(vec![
            matrix(
                core_domain::policy::Module::Admin,
                core_domain::policy::Action::Edit,
            ),
            matrix(
                core_domain::policy::Module::Tickets,
                core_domain::policy::Action::Edit,
            ),
        ])]);
        doc.validate_authority(&at_publish, &org)
            .expect("publish held tickets:edit");

        // Later: the grant is gone (a custom role edit, a preset restore, a
        // role removed). The SAME stored document is re-checked when it runs.
        let at_run = permissions_of_roles(&[role_with(vec![matrix(
            core_domain::policy::Module::Admin,
            core_domain::policy::Action::Edit,
        )])]);
        let refusal = doc
            .validate_authority(&at_run, &org)
            .expect_err("the run must refuse authority nobody holds now");
        match &refusal {
            WorkflowDocError::NodeAuthority {
                id,
                node_type,
                permission,
            } => {
                assert_eq!(id, "a");
                assert_eq!(node_type, "ticket.update");
                assert_eq!(permission, "tickets:edit");
            }
            other => panic!("expected a node-authority refusal, got {other:?}"),
        }

        // The refusal is recorded against the run, naming the node, the
        // authority and the author whose grant changed.
        let run_id = uuid::Uuid::now_v7();
        let rule_id = uuid::Uuid::now_v7();
        let event = authority_audit_event(
            uuid::Uuid::now_v7(),
            run_id,
            Some(rule_id),
            author,
            &refusal,
        );
        assert_eq!(event.action, AUTHORITY_REFUSED_ACTION);
        assert_eq!(event.entity_type.as_deref(), Some("workflow_run"));
        assert_eq!(
            event.entity_id.as_deref(),
            Some(run_id.to_string().as_str())
        );
        assert!(matches!(event.actor, Actor::System));
        assert_eq!(event.detail["node"], json!("a"));
        assert_eq!(event.detail["node_type"], json!("ticket.update"));
        assert_eq!(event.detail["authority"], json!("tickets:edit"));
        assert_eq!(event.detail["author_id"], json!(author.to_string()));
        assert_eq!(event.detail["rule_id"], json!(rule_id.to_string()));
        assert_eq!(event.detail["code"], json!("node_authority"));
        assert!(event.detail["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("tickets:edit"));
    }

    #[test]
    fn a_run_refuses_a_kind_the_org_switched_off_after_publish() {
        let doc = published_ticket_graph();
        let author_roles = [role_with(vec![
            matrix(
                core_domain::policy::Module::Admin,
                core_domain::policy::Action::Edit,
            ),
            matrix(
                core_domain::policy::Module::Tickets,
                core_domain::policy::Action::Edit,
            ),
        ])];
        let permissions = permissions_of_roles(&author_roles);
        // Enabled at publish: the author's grant is enough.
        doc.validate_authority(&permissions, &OrgNodePolicy::defaults())
            .expect("enabled at publish");

        // The org switches the kind off afterwards; the run refuses it even
        // though the author still holds the authority.
        let org = OrgNodePolicy::from_setting(Some(&json!("ticket.update")));
        let refusal = doc
            .validate_authority(&permissions, &org)
            .expect_err("a switched-off kind is refused at run");
        assert!(matches!(refusal, WorkflowDocError::NodeKindDisabled { .. }));
        let event = authority_audit_event(
            uuid::Uuid::now_v7(),
            uuid::Uuid::now_v7(),
            None,
            uuid::Uuid::now_v7(),
            &refusal,
        );
        assert_eq!(event.detail["code"], json!("node_kind_disabled"));
    }

    #[test]
    fn the_role_union_is_what_the_gate_asks() {
        // Two roles, overlapping grants: the union is de-duplicated and holds
        // both, exactly as the auth layer's principal does.
        let roles = [
            role_with(vec![matrix(
                core_domain::policy::Module::Tickets,
                core_domain::policy::Action::Edit,
            )]),
            role_with(vec![
                matrix(
                    core_domain::policy::Module::Tickets,
                    core_domain::policy::Action::Edit,
                ),
                Permission::ManagePlugins,
            ]),
        ];
        let permissions = permissions_of_roles(&roles);
        assert_eq!(permissions.len(), 2, "no duplicate grants: {permissions:?}");
        assert!(permissions.contains(&Permission::ManagePlugins));
        assert!(permissions.contains(&matrix(
            core_domain::policy::Module::Tickets,
            core_domain::policy::Action::Edit
        )));
        assert!(permissions_of_roles(&[]).is_empty());
    }

    #[test]
    fn step_recovery_round_trips_edges_index_and_last_error() {
        let doc = WorkflowDocument::parse(&json!({
            "version": core_domain::workflow_document::DOCUMENT_VERSION,
            "nodes": [
                { "id": "a", "node_type": "ticket.update", "params": { "fields": { "priority": "p2" } } },
                { "id": "b", "node_type": "flow.stop", "params": {} },
                { "id": "c", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "a", "to": "b", "label": core_domain::workflow_document::ERROR_LABEL },
                { "from": "a", "to": "c" }
            ]
        }))
        .expect("the document is legal");
        let node = doc
            .nodes
            .iter()
            .find(|node| node.id == "a")
            .expect("node a");
        let mut cursor = WorkflowCursor::start();
        cursor.index = 9;
        cursor.parked_node = Some("old-park".into());
        cursor.last_error = Some(json!({ "errorClass": "expired" }));
        let saved = continue_recovery(
            &cursor,
            EdgeOutcome::Labels(vec![core_domain::workflow_document::ERROR_LABEL.to_string()]),
        )
        .expect("the continuation encodes");
        let Some(StepRecovery::Continue {
            index,
            edges,
            last_error,
        }) = parse_step_recovery(Some(&saved)).expect("the continuation decodes")
        else {
            panic!("expected a continue continuation");
        };
        let mut recovered = WorkflowCursor::start();
        apply_continue_recovery(
            &mut recovered,
            &doc,
            node,
            json!({ "ok": true }),
            index,
            edges,
            last_error,
        );
        assert_eq!(recovered.index, 9, "the consumed step index is restored");
        assert_eq!(recovered.outputs["a"], json!({ "ok": true }));
        assert_eq!(recovered.parked_node, None);
        assert_eq!(
            recovered.last_error,
            Some(json!({ "errorClass": "expired" }))
        );
        assert!(recovered
            .completed
            .contains(&core_domain::workflow_document::edge_key(
                "a",
                "b",
                Some(core_domain::workflow_document::ERROR_LABEL),
            )));
        assert!(
            !recovered
                .completed
                .contains(&core_domain::workflow_document::edge_key("a", "c", None)),
            "recovery fires only the recorded edge outcome"
        );
    }

    #[test]
    fn legacy_succeeded_steps_continue_unless_the_node_is_terminal() {
        let output = json!({ "value": "legacy" });
        assert!(matches!(
            succeeded_without_recovery("flow.stop", None),
            SucceededWithoutRecovery::Terminal
        ));
        assert!(matches!(
            succeeded_without_recovery(FLOW_FOREACH, None),
            SucceededWithoutRecovery::Terminal
        ));
        assert!(matches!(
            succeeded_without_recovery("ticket.update", Some(&output)),
            SucceededWithoutRecovery::Legacy(_)
        ));
        assert!(matches!(
            succeeded_without_recovery("ticket.update", None),
            SucceededWithoutRecovery::Missing
        ));
        // A legacy foreach that finished normally has its recorded output and
        // resumes with all outgoing edges.
        let foreach_output = json!({ "processed": 2, "batches": 1 });
        assert!(matches!(
            succeeded_without_recovery(FLOW_FOREACH, Some(&foreach_output)),
            SucceededWithoutRecovery::Legacy(_)
        ));
        assert!(matches!(
            legacy_edge_outcome(&json!({ "branch": "error" })),
            EdgeOutcome::Labels(labels) if labels == vec!["error".to_string()]
        ));
        assert!(matches!(
            legacy_edge_outcome(&json!({ "case": "vip" })),
            EdgeOutcome::Labels(labels) if labels == vec!["vip".to_string()]
        ));
        assert!(matches!(
            legacy_edge_outcome(&json!({ "value": "x" })),
            EdgeOutcome::All
        ));
    }

    #[test]
    fn interrupted_steps_only_replay_when_the_node_is_safe_to_repeat() {
        // Deterministic/idempotent nodes reuse their unfinished attempt row.
        assert!(replay_safe_node("ticket.sendConfirmation"));
        assert!(replay_safe_node("email.send"));
        assert!(replay_safe_node("csat.request"));
        assert!(replay_safe_node("value.reference"));
        assert!(replay_safe_node("flow.branch"));
        // Mutable writes and non-idempotent writes fail cleanly instead of
        // repeating a change a person may have superseded.
        assert!(!replay_safe_node("ticket.setPriority"));
        assert!(!replay_safe_node("ticket.addChecklistItem"));
        assert!(!replay_safe_node("ticket.comment"));
        assert!(!replay_safe_node("notification.send"));
        assert!(!replay_safe_node("ticket.sendConfirmation.unknown"));
    }
}
