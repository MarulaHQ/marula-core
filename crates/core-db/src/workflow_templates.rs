//! Workflow template catalogue persistence (issue #539).
//!
//! The shipped catalogue is code (`core_domain::workflow_templates`). This
//! module owns per-org install state: idempotent seeding for new and
//! upgraded orgs, install snapshots used by update previews, dismissal,
//! setup confirmation and fork lineage.
//!
//! Query style: runtime `sqlx::query` statements, because migration 0287 added
//! the install/state tables and new nullable lineage columns to
//! `automation_rules`; converting all statements to checked macros requires a
//! migrated database and a regenerated workspace `.sqlx` offline cache. Every
//! call runs inside an org-bound transaction (RLS).

use crate::automations::WorkflowDocumentRecord;
use crate::{DbError, DbResult};
use chrono::{DateTime, Utc};
use core_domain::automations::AutomationSubjectKind;
use core_domain::entities::{Actor, AuditEvent};
use core_domain::settings as registry;
use core_domain::workflow_templates::{self, LegacySeedPolicy, WorkflowTemplate};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct InstallRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workflow_id: Uuid,
    pub template_key: String,
    pub template_version: i32,
    pub base_definition: Value,
    pub dismissed_version: Option<i32>,
    pub setup_confirmed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

type InstallTuple = (
    Uuid,
    Uuid,
    Uuid,
    String,
    i32,
    Value,
    Option<i32>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
    DateTime<Utc>,
);

const INSTALL_COLS: &str = "id, org_id, workflow_id, template_key, template_version, \
    base_definition, dismissed_version, setup_confirmed_at, created_at, updated_at";

fn install_from(row: InstallTuple) -> InstallRow {
    let (
        id,
        org_id,
        workflow_id,
        template_key,
        template_version,
        base_definition,
        dismissed_version,
        setup_confirmed_at,
        created_at,
        updated_at,
    ) = row;
    InstallRow {
        id,
        org_id,
        workflow_id,
        template_key,
        template_version,
        base_definition,
        dismissed_version,
        setup_confirmed_at,
        created_at,
        updated_at,
    }
}

/// The first active owner (fallback: admin) of an org. Used as the initial
/// owner/author of seeded workflows. Returns `None` only for an org with no
/// active privileged user yet; the sync skips seeding in that case and a
/// later sync (or explicit repair) picks it up.
pub async fn default_owner_for_org(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Option<Uuid>> {
    let row: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT u.id
             FROM users u
             JOIN user_roles ur ON ur.user_id = u.id
             JOIN roles r ON r.id = ur.role_id
            WHERE u.org_id = $1 AND u.is_active
              AND r.org_id = $1 AND r.builtin IN ('owner','admin')
            ORDER BY CASE WHEN r.builtin = 'owner' THEN 0 ELSE 1 END,
                     u.created_at ASC
            LIMIT 1"#,
    )
    .bind(org_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row)
}

/// The digest of the catalogue last synced into this org, if any.
pub async fn state_digest(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Option<String>> {
    let digest: Option<String> = sqlx::query_scalar(
        "SELECT catalogue_digest FROM workflow_template_org_state WHERE org_id = $1",
    )
    .bind(org_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(digest)
}

async fn set_state_digest(conn: &mut PgConnection, org_id: Uuid, digest: &str) -> DbResult<()> {
    sqlx::query(
        r#"INSERT INTO workflow_template_org_state (org_id, catalogue_digest, synced_at)
           VALUES ($1, $2, now())
           ON CONFLICT (org_id) DO UPDATE
             SET catalogue_digest = EXCLUDED.catalogue_digest, synced_at = now()"#,
    )
    .bind(org_id)
    .bind(digest)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Initial seeding decision for one default workflow copy.
struct SeedActivation {
    enabled: bool,
    paused_at: Option<DateTime<Utc>>,
    source: &'static str,
    detail: Value,
}

fn default_activation(template: &WorkflowTemplate) -> SeedActivation {
    let enabled = !template.external_side_effects;
    SeedActivation {
        enabled,
        paused_at: if enabled { None } else { Some(Utc::now()) },
        source: "default",
        detail: serde_json::json!({}),
    }
}

async fn legacy_org(conn: &mut PgConnection, org_id: Uuid) -> DbResult<bool> {
    let marked: Option<bool> = sqlx::query_scalar!(
        "SELECT EXISTS(SELECT 1 FROM workflow_legacy_orgs WHERE org_id = $1)",
        org_id,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(marked.unwrap_or(false))
}

fn set_input_default(document: &mut Value, key: &str, value: Value) -> bool {
    let Some(inputs) = document.get_mut("inputs").and_then(Value::as_array_mut) else {
        return false;
    };
    if let Some(input) = inputs
        .iter_mut()
        .find(|item| item.get("key").and_then(Value::as_str) == Some(key))
    {
        input["default"] = value;
        return true;
    }
    false
}

fn apply_confirmation_copy(
    document: &mut Value,
    subject: Option<&str>,
    body: &str,
    html: Option<&str>,
) {
    if let Some(subject) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        set_input_default(
            document,
            "subject_template",
            Value::String(subject.to_string()),
        );
    }
    if !body.trim().is_empty() {
        set_input_default(document, "body_template", Value::String(body.to_string()));
    }
    if let Some(html) = html.filter(|s| !s.trim().is_empty()) {
        set_input_default(document, "html_template", Value::String(html.to_string()));
    }
}

fn setting_string(value: Option<&Value>, fallback: &str) -> String {
    value
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| fallback.to_string())
}

fn setting_i64(value: Option<&Value>, fallback: i64) -> i64 {
    value.and_then(Value::as_i64).unwrap_or(fallback)
}

fn apply_csat_parameters(
    document: &mut Value,
    min_interval_hours: i64,
    token_ttl_days: i64,
    quiet_from: &str,
    quiet_until: &str,
) {
    set_input_default(
        document,
        "min_interval_hours",
        Value::Number(min_interval_hours.into()),
    );
    set_input_default(
        document,
        "token_ttl_days",
        Value::Number(token_ttl_days.into()),
    );
    set_input_default(
        document,
        "quiet_from",
        Value::String(quiet_from.to_string()),
    );
    set_input_default(
        document,
        "quiet_until",
        Value::String(quiet_until.to_string()),
    );
}

async fn activation_for_template(
    conn: &mut PgConnection,
    org_id: Uuid,
    legacy: bool,
    template: &WorkflowTemplate,
) -> DbResult<(WorkflowTemplate, SeedActivation)> {
    let mut prepared = template.clone();
    let Some(policy) = workflow_templates::legacy_seed_policy(&template.key) else {
        return Ok((prepared, default_activation(template)));
    };
    match policy {
        LegacySeedPolicy::TicketConfirmation => {
            if !legacy {
                return Ok((prepared, default_activation(template)));
            }
            // Existing organisations sent the confirmation unconditionally.
            // Preserve any org-edited stored copy by moving it into the
            // workflow's editable inputs.
            if let Some(entry) = crate::templates::find_org_template(
                &mut *conn,
                org_id,
                "email",
                "ticket_created_confirmation",
            )
            .await?
            {
                apply_confirmation_copy(
                    &mut prepared.document,
                    entry.subject.as_deref(),
                    &entry.body,
                    entry.html.as_deref(),
                );
            }
            Ok((
                prepared,
                SeedActivation {
                    enabled: true,
                    paused_at: None,
                    source: "legacy_ticket_confirmation",
                    detail: serde_json::json!({ "legacy_org": true }),
                },
            ))
        }
        LegacySeedPolicy::CsatSettings => {
            if !legacy {
                return Ok((prepared, default_activation(template)));
            }
            let send =
                crate::settings::get_org_value(&mut *conn, org_id, registry::CSAT_SEND_ON_RESOLVE)
                    .await?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
            let min_interval_hours = setting_i64(
                crate::settings::get_org_value(
                    &mut *conn,
                    org_id,
                    registry::CSAT_MIN_INTERVAL_HOURS,
                )
                .await?
                .as_ref(),
                168,
            )
            .clamp(0, 8_760);
            let token_ttl_days = setting_i64(
                crate::settings::get_org_value(&mut *conn, org_id, registry::CSAT_TOKEN_TTL_DAYS)
                    .await?
                    .as_ref(),
                14,
            )
            .clamp(1, 90);
            let quiet_from = setting_string(
                crate::settings::get_org_value(&mut *conn, org_id, registry::CSAT_QUIET_FROM)
                    .await?
                    .as_ref(),
                "",
            );
            let quiet_until = setting_string(
                crate::settings::get_org_value(&mut *conn, org_id, registry::CSAT_QUIET_UNTIL)
                    .await?
                    .as_ref(),
                "",
            );
            // The old worker ignored an incomplete or unparsable window and
            // sent surveys with no quiet hours. Carry that effective behavior
            // into the workflow instead of installing a document that fails
            // on every close.
            let timezone = setting_string(
                crate::settings::get_org_value(
                    &mut *conn,
                    org_id,
                    registry::GENERAL_DEFAULT_TIMEZONE,
                )
                .await?
                .as_ref(),
                "UTC",
            );
            let (quiet_from, quiet_until) = core_domain::csat::normalize_legacy_quiet_bounds(
                quiet_from,
                quiet_until,
                &timezone,
            );
            apply_csat_parameters(
                &mut prepared.document,
                min_interval_hours,
                token_ttl_days,
                &quiet_from,
                &quiet_until,
            );
            Ok((
                prepared,
                SeedActivation {
                    enabled: send,
                    paused_at: if send { None } else { Some(Utc::now()) },
                    source: "legacy_csat_settings",
                    detail: serde_json::json!({
                        "legacy_org": legacy,
                        "csat_send_on_resolve": send,
                        "min_interval_hours": min_interval_hours,
                        "token_ttl_days": token_ttl_days,
                        "quiet_from": quiet_from,
                        "quiet_until": quiet_until,
                    }),
                },
            ))
        }
    }
}

async fn record_default_install(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    template: &WorkflowTemplate,
    activation: &SeedActivation,
) -> DbResult<()> {
    let detail = serde_json::json!({
        "template_key": template.key,
        "template_version": template.version,
        "workflow_id": workflow_id,
        "enabled": activation.enabled,
        "paused": activation.paused_at.is_some(),
        "source": activation.source,
        "migration": activation.detail,
    });
    crate::audit::insert(
        &mut *conn,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: Actor::System,
            action: "workflow.template_installed".into(),
            entity_type: Some("workflow".into()),
            entity_id: Some(workflow_id.to_string()),
            detail,
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await
}

/// Idempotently installs the default templates for one org.
///
/// * Missing defaults are inserted as org-owned workflow rows and linked to
///   an install record holding the shipped base document.
/// * An existing row for the same template key is never overwritten or
///   duplicated — an archived copy still blocks a second default install
///   (restore/recreate is explicit).
/// * Side-effecting defaults start disabled with `paused_at` set; a fresh
///   org can never surprise-send or mutate privileged state.
///
/// Returns the number of workflow rows installed.
pub async fn sync_org_templates(
    conn: &mut PgConnection,
    org_id: Uuid,
    actor: Option<Uuid>,
) -> DbResult<usize> {
    workflow_templates::validate_catalogue()
        .map_err(|e| DbError::Corrupt(format!("workflow template catalogue: {e}")))?;
    // Serialise catalogue reconciliation for this org so two workers booting
    // against the same upgrade cannot both observe the old digest and insert
    // duplicate default workflows/installs.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
        .bind(org_id.to_string())
        .execute(&mut *conn)
        .await?;
    let digest = workflow_templates::catalogue_digest();
    if state_digest(conn, org_id).await?.as_deref() == Some(digest.as_str()) {
        return Ok(0);
    }
    let Some(owner) = (match actor {
        Some(id) => Some(id),
        None => default_owner_for_org(conn, org_id).await?,
    }) else {
        return Ok(0);
    };

    let legacy = legacy_org(conn, org_id).await?;
    let mut installed = 0usize;
    for template in workflow_templates::catalogue() {
        if !template.install_by_default {
            continue;
        }
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM automation_rules WHERE org_id = $1 AND template_key = $2 LIMIT 1",
        )
        .bind(org_id)
        .bind(&template.key)
        .fetch_optional(&mut *conn)
        .await?;
        if existing.is_some() {
            continue;
        }
        let (prepared, activation) =
            activation_for_template(conn, org_id, legacy, &template).await?;
        let rec = insert_template_workflow(
            conn,
            org_id,
            owner,
            &prepared,
            &template.document,
            &activation,
        )
        .await?;
        // The one-time migration report covers every default an existing org
        // gains during the upgrade, including the paused ones, so an operator
        // can see exactly what was seeded and what stayed off. Fresh orgs get
        // the safe defaults without an audit trail claiming a migration.
        if legacy {
            record_default_install(conn, org_id, rec.id, &prepared, &activation).await?;
        }
        installed += 1;
    }
    set_state_digest(conn, org_id, &digest).await?;
    Ok(installed)
}

/// Sync every org after a worker upgrade. Each org gets its own org-bound
/// transaction; one org's failure is logged and does not stop the rest.
pub async fn sync_all_org_templates(pool: &PgPool) -> DbResult<usize> {
    let org_ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM orgs ORDER BY created_at")
        .fetch_all(pool)
        .await?;
    let mut total = 0usize;
    for org_id in org_ids {
        let result = async {
            let mut tx = pool.begin().await?;
            crate::set_org(&mut tx, org_id).await?;
            let installed = sync_org_templates(&mut tx, org_id, None).await?;
            tx.commit().await?;
            Ok::<usize, DbError>(installed)
        }
        .await;
        match result {
            Ok(n) => total += n,
            Err(error) => {
                tracing::warn!(%org_id, %error, "workflow template sync failed for org");
            }
        }
    }
    Ok(total)
}

fn unique_name(base: &str, key: &str, taken: bool) -> String {
    if !taken {
        base.to_string()
    } else {
        format!("{base} ({key})")
    }
}

async fn insert_template_workflow(
    conn: &mut PgConnection,
    org_id: Uuid,
    owner: Uuid,
    template: &WorkflowTemplate,
    base_document: &Value,
    activation: &SeedActivation,
) -> DbResult<WorkflowDocumentRecord> {
    let id = Uuid::now_v7();
    let name_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM automation_rules WHERE org_id = $1 AND name = $2)",
    )
    .bind(org_id)
    .bind(&template.name)
    .fetch_one(&mut *conn)
    .await?;
    let base_name = template.name.clone();
    let mut name = unique_name(&base_name, &template.key, name_exists);
    // Retry with a short suffix if even that collides.
    if name != base_name {
        let again: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM automation_rules WHERE org_id = $1 AND name = $2)",
        )
        .bind(org_id)
        .bind(&name)
        .fetch_one(&mut *conn)
        .await?;
        if again {
            // UUIDv7's leading hex digits are a timestamp prefix shared by
            // rapid copies; suffix from the random tail instead.
            name = format!("{base_name} ({})", &id.simple().to_string()[24..]);
        }
    }
    let enabled = activation.enabled;
    let paused_at = activation.paused_at;
    let row = sqlx::query(
        r#"INSERT INTO automation_rules
             (id, org_id, subject_kind, name, trigger_event, conditions, actions,
              enabled, revision, definition, created_by, trigger_filter,
              template_key, template_version, paused_at)
           VALUES ($1, $2, $3, $4, $5, '[]'::jsonb, '[]'::jsonb,
                   $6, 1, $7, $8, '{}'::jsonb, $9, $10, $11)
           RETURNING id"#,
    )
    .bind(id)
    .bind(org_id)
    .bind(template.subject_kind.as_str())
    .bind(&name)
    .bind(
        template
            .trigger_event
            .as_deref()
            .unwrap_or("ticket.created"),
    )
    .bind(enabled)
    .bind(&template.document)
    .bind(owner)
    .bind(&template.key)
    .bind(template.version as i32)
    .bind(paused_at)
    .fetch_one(&mut *conn)
    .await?;
    let workflow_id: Uuid = sqlx::Row::get(&row, "id");
    sqlx::query(
        r#"INSERT INTO workflow_template_installs
             (id, org_id, workflow_id, template_key, template_version, base_definition)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
    )
    .bind(Uuid::now_v7())
    .bind(org_id)
    .bind(workflow_id)
    .bind(&template.key)
    .bind(template.version as i32)
    // The install baseline stays the shipped document even when the org copy
    // starts with migrated legacy values; template updates therefore see
    // those values as local customisation and preserve them.
    .bind(base_document)
    .execute(&mut *conn)
    .await?;
    crate::automations::get_workflow_document(&mut *conn, org_id, workflow_id).await
}

/// Inserts a workflow created from a template or forked from another copy.
/// A template-created workflow starts as a draft (`enabled = false`); a fork
/// is independent and carries no template update binding.
#[allow(clippy::too_many_arguments)]
pub async fn insert_workflow_from_catalogue(
    conn: &mut PgConnection,
    id: Uuid,
    org_id: Uuid,
    created_by: Uuid,
    name: &str,
    template: &WorkflowTemplate,
    fork_source: Option<Uuid>,
) -> DbResult<WorkflowDocumentRecord> {
    let from_template = fork_source.is_none();
    let subject_kind = template.subject_kind.as_str();
    sqlx::query(
        r#"INSERT INTO automation_rules
             (id, org_id, subject_kind, name, trigger_event, conditions, actions,
              enabled, revision, definition, created_by, trigger_filter,
              template_key, template_version, forked_from, paused_at)
           VALUES ($1, $2, $3, $4, $5, '[]'::jsonb, '[]'::jsonb,
                   false, 1, $6, $7, '{}'::jsonb, $8, $9, $10, NULL)"#,
    )
    .bind(id)
    .bind(org_id)
    .bind(subject_kind)
    .bind(name)
    .bind(
        template
            .trigger_event
            .as_deref()
            .unwrap_or("ticket.created"),
    )
    .bind(&template.document)
    .bind(created_by)
    .bind(if from_template {
        Some(template.key.as_str())
    } else {
        None
    })
    .bind(if from_template {
        Some(template.version as i32)
    } else {
        None
    })
    .bind(fork_source)
    .execute(&mut *conn)
    .await?;
    if from_template {
        sqlx::query(
            r#"INSERT INTO workflow_template_installs
                 (id, org_id, workflow_id, template_key, template_version, base_definition)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
        )
        .bind(Uuid::now_v7())
        .bind(org_id)
        .bind(id)
        .bind(&template.key)
        .bind(template.version as i32)
        .bind(&template.document)
        .execute(&mut *conn)
        .await?;
    }
    crate::automations::get_workflow_document(&mut *conn, org_id, id).await
}

/// Inserts a fork using the current workflow definition rather than a
/// shipped template document. Used when duplicating a custom workflow.
#[allow(clippy::too_many_arguments)]
pub async fn insert_fork(
    conn: &mut PgConnection,
    id: Uuid,
    org_id: Uuid,
    created_by: Uuid,
    source: &WorkflowDocumentRecord,
    name: &str,
) -> DbResult<WorkflowDocumentRecord> {
    sqlx::query(
        r#"INSERT INTO automation_rules
             (id, org_id, subject_kind, name, trigger_event, conditions, actions,
              enabled, revision, definition, created_by, trigger_filter,
              forked_from, paused_at)
           VALUES ($1, $2, $3, $4, $5, '[]'::jsonb, '[]'::jsonb,
                   false, 1, $6, $7, $8, $9, NULL)"#,
    )
    .bind(id)
    .bind(org_id)
    .bind(source.subject_kind.as_str())
    .bind(name)
    .bind(&source.trigger_event)
    .bind(&source.definition)
    .bind(created_by)
    .bind(&source.trigger_filter)
    .bind(source.id)
    .execute(&mut *conn)
    .await?;
    crate::automations::get_workflow_document(&mut *conn, org_id, id).await
}

pub async fn get_install(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
) -> DbResult<Option<InstallRow>> {
    let row = sqlx::query_as::<_, InstallTuple>(&format!(
        "SELECT {INSTALL_COLS} FROM workflow_template_installs
          WHERE org_id = $1 AND workflow_id = $2"
    ))
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(install_from))
}

pub async fn list_installs(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<InstallRow>> {
    let rows = sqlx::query_as::<_, InstallTuple>(&format!(
        "SELECT {INSTALL_COLS} FROM workflow_template_installs
          WHERE org_id = $1 ORDER BY created_at"
    ))
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(install_from).collect())
}

/// Records the current shipped document as the new installed baseline after
/// an explicit apply/reset. Returns the updated row.
pub async fn mark_applied(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    template: &WorkflowTemplate,
) -> DbResult<InstallRow> {
    let row = sqlx::query_as::<_, InstallTuple>(&format!(
        "UPDATE workflow_template_installs
            SET template_version = $3,
                base_definition = $4,
                dismissed_version = NULL,
                updated_at = now()
          WHERE org_id = $1 AND workflow_id = $2
          RETURNING {INSTALL_COLS}"
    ))
    .bind(org_id)
    .bind(workflow_id)
    .bind(template.version as i32)
    .bind(&template.document)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    sqlx::query(
        "UPDATE automation_rules SET template_version = $3, updated_at = now()
          WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(template.version as i32)
    .execute(&mut *conn)
    .await?;
    Ok(install_from(row))
}

pub async fn dismiss_version(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    version: i32,
) -> DbResult<InstallRow> {
    let row = sqlx::query_as::<_, InstallTuple>(&format!(
        "UPDATE workflow_template_installs
            SET dismissed_version = $3, updated_at = now()
          WHERE org_id = $1 AND workflow_id = $2
          RETURNING {INSTALL_COLS}"
    ))
    .bind(org_id)
    .bind(workflow_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(install_from(row))
}

pub async fn confirm_setup(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
) -> DbResult<InstallRow> {
    let row = sqlx::query_as::<_, InstallTuple>(&format!(
        "UPDATE workflow_template_installs
            SET setup_confirmed_at = COALESCE(setup_confirmed_at, now()),
                updated_at = now()
          WHERE org_id = $1 AND workflow_id = $2
          RETURNING {INSTALL_COLS}"
    ))
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(install_from(row))
}

/// Row-locks one workflow before a read-modify-write decision, so an archive
/// committed during a concurrent setup confirmation or update apply cannot be
/// overwritten by stale state.
pub async fn lock_workflow_row(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
) -> DbResult<()> {
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM automation_rules
          WHERE org_id = $1 AND id = $2 AND definition IS NOT NULL
          FOR UPDATE",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *conn)
    .await?;
    locked.map(|_| ()).ok_or(DbError::NotFound)
}

/// Sets the workflow's lifecycle fields directly (archive/restore/pause/
/// confirm setup) and returns the fresh document row. Kept separate from
/// [`crate::automations::update_workflow`] so the public PATCH route continues
/// to own only client-editable fields.
pub async fn set_lifecycle(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    enabled: Option<bool>,
    paused_at: Option<Option<DateTime<Utc>>>,
    archived_at: Option<Option<DateTime<Utc>>>,
) -> DbResult<WorkflowDocumentRecord> {
    lock_workflow_row(&mut *conn, org_id, workflow_id).await?;
    let current =
        crate::automations::get_workflow_document(&mut *conn, org_id, workflow_id).await?;
    let new_paused = paused_at.unwrap_or(current.paused_at);
    let new_archived = archived_at.unwrap_or(current.archived_at);
    let new_enabled = if new_archived.is_some() {
        false
    } else {
        enabled.unwrap_or(current.enabled)
    };
    sqlx::query(
        "UPDATE automation_rules
            SET enabled = $3, paused_at = $4, archived_at = $5, updated_at = now()
          WHERE org_id = $1 AND id = $2 AND definition IS NOT NULL",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(new_enabled)
    .bind(new_paused)
    .bind(new_archived)
    .execute(&mut *conn)
    .await?;
    crate::automations::get_workflow_document(&mut *conn, org_id, workflow_id).await
}

/// Counts template-linked workflows for one org (used by tests/UI readiness).
pub async fn count_installs(conn: &mut PgConnection, org_id: Uuid) -> DbResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM workflow_template_installs WHERE org_id = $1",
    )
    .bind(org_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(count)
}

/// Whether a workflow row with this name exists (used by templates/use name
/// deconfliction). Keeps the SQL in core-db.
pub async fn workflow_name_taken(
    conn: &mut PgConnection,
    org_id: Uuid,
    name: &str,
) -> DbResult<bool> {
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM automation_rules WHERE org_id = $1 AND name = $2)",
    )
    .bind(org_id)
    .bind(name)
    .fetch_one(&mut *conn)
    .await?;
    Ok(taken)
}

/// Returns `requested` when it is free, otherwise a deterministic suffixed
/// variant derived from `id`'s random tail. UUIDv7 ids share their leading
/// hex characters for long windows, so suffixing from the prefix collides on
/// rapid repeated copies; the tail is the random part.
pub async fn unique_workflow_name(
    conn: &mut PgConnection,
    org_id: Uuid,
    requested: &str,
    id: Uuid,
) -> DbResult<String> {
    // Serialize name selection per org so two concurrent uses/forks cannot both
    // pick the same free name and race into the unique constraint at insert.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
        .bind(format!("workflow_name:{org_id}"))
        .execute(&mut *conn)
        .await?;
    if !workflow_name_taken(conn, org_id, requested).await? {
        return Ok(requested.to_string());
    }
    let simple = id.simple().to_string();
    for len in [8usize, 12] {
        let candidate = format!("{} ({})", requested, &simple[simple.len() - len..]);
        if !workflow_name_taken(conn, org_id, &candidate).await? {
            return Ok(candidate);
        }
    }
    Ok(format!("{} ({})", requested, id))
}

/// Ensures a workflow's subject/trigger fields stay valid for a template.
pub fn template_subject(template: &WorkflowTemplate) -> AutomationSubjectKind {
    template.subject_kind
}
