//! Client lifecycle persistence (issue #527): append-only events. The
//! `clients` current-state fields are updated by the database trigger in
//! migration 0278 when an event is inserted, so the two cannot drift.

use crate::{DbError, DbResult};
use chrono::{DateTime, NaiveDate, Utc};
use core_domain::entities::{ClientLifecycleEvent, ClientLifecycleState};
use sqlx::Postgres;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
struct LifecycleEventRow {
    id: Uuid,
    org_id: Uuid,
    client_id: Uuid,
    state: String,
    effective_on: NaiveDate,
    reason: Option<String>,
    actor_user_id: Option<Uuid>,
    origin: String,
    created_at: DateTime<Utc>,
}

fn event_row(row: LifecycleEventRow) -> DbResult<ClientLifecycleEvent> {
    let state = ClientLifecycleState::from_str(&row.state)
        .map_err(|_| DbError::Corrupt(format!("unknown lifecycle event state: {}", row.state)))?;
    Ok(ClientLifecycleEvent {
        id: row.id,
        org_id: row.org_id,
        client_id: row.client_id,
        state,
        effective_on: row.effective_on,
        reason: row.reason,
        actor_user_id: row.actor_user_id,
        origin: row.origin,
        created_at: row.created_at,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_event<'e, E>(
    executor: E,
    org_id: Uuid,
    client_id: Uuid,
    id: Uuid,
    state: ClientLifecycleState,
    effective_on: NaiveDate,
    reason: Option<&str>,
    actor_user_id: Option<Uuid>,
    origin: &str,
    created_at: DateTime<Utc>,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO client_lifecycle_events
             (id, org_id, client_id, state, effective_on, reason, actor_user_id, origin, created_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
        id,
        org_id,
        client_id,
        state.as_str(),
        effective_on,
        reason,
        actor_user_id,
        origin,
        created_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn list_events<'e, E>(
    executor: E,
    org_id: Uuid,
    client_id: Uuid,
) -> DbResult<Vec<ClientLifecycleEvent>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let rows = sqlx::query_as!(
        LifecycleEventRow,
        r#"SELECT id, org_id, client_id, state, effective_on, reason, actor_user_id,
                  origin, created_at
           FROM client_lifecycle_events
           WHERE org_id = $1 AND client_id = $2
           ORDER BY effective_on, created_at, id"#,
        org_id,
        client_id,
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter().map(event_row).collect()
}

/// The effective date of the latest recorded lifecycle event, if any. Used by
/// the transition validator to refuse out-of-order history.
pub async fn latest_effective_on<'e, E>(
    executor: E,
    org_id: Uuid,
    client_id: Uuid,
) -> DbResult<Option<NaiveDate>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let latest = sqlx::query_scalar!(
        r#"SELECT max(effective_on) FROM client_lifecycle_events
           WHERE org_id = $1 AND client_id = $2"#,
        org_id,
        client_id,
    )
    .fetch_one(executor)
    .await?;
    Ok(latest)
}
