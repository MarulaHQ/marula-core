//! Reads behind the workspace bootstrap snapshot (the shell's first load).
//!
//! Purpose: every query here answers one field of `GET /api/v1/workspace/bootstrap`
//! without opening a transaction of its own — the route composes them inside
//! one `REPEATABLE READ` org-bound transaction so the body and its revision
//! come from the same committed state.
//!
//! Non-purpose: no projection of settings or board lists here (those live in
//! `settings`, `boards`, `orgs`, `email`); no write paths.

use crate::tickets::ClientVisibility;
use crate::DbResult;
use sqlx::PgConnection;
use uuid::Uuid;

/// Most staff names one bootstrap carries. The directory is a lookup, not an
/// export: an org past this sees the first page only, and the staff pickers
/// that need more read `/org/users` themselves.
pub const STAFF_LIMIT: i64 = 200;

/// The client directory's default and ceiling page sizes. Past the page the
/// caller passes `clients_offset`; the directory never silently truncates.
pub const CLIENT_DIRECTORY_LIMIT_DEFAULT: i64 = 200;
pub const CLIENT_DIRECTORY_LIMIT_MAX: i64 = 200;

/// Current per-org bootstrap revision. A missing row reads `0` — no write has
/// committed yet, so the version is still the initial one.
pub async fn bootstrap_version(conn: &mut PgConnection, org_id: Uuid) -> DbResult<i64> {
    let version = sqlx::query_scalar!(
        "SELECT version FROM org_bootstrap_versions WHERE org_id = $1",
        org_id
    )
    .fetch_optional(&mut *conn)
    .await?;
    Ok(version.unwrap_or(0))
}

/// Bumps the org's bootstrap revision directly.
///
/// The outbox trigger covers mutations that emit a domain event. A write that
/// changes a field the snapshot carries but emits no outbox event (the caller's
/// own profile name/timezone) would otherwise leave caches revalidating to a
/// stale `304`; this is the explicit bump for that path.
pub async fn bump_bootstrap_version(conn: &mut PgConnection, org_id: Uuid) -> DbResult<i64> {
    let version = sqlx::query_scalar!(
        r#"INSERT INTO org_bootstrap_versions (org_id, version, updated_at)
           VALUES ($1, 1, now())
           ON CONFLICT (org_id) DO UPDATE
             SET version = org_bootstrap_versions.version + 1,
                 updated_at = now()
           RETURNING version"#,
        org_id
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(version)
}

/// Latest outbox event row id in this org, used as the SSE resume cursor for
/// the snapshot. The cursor is the row with the highest `bootstrap_version`:
/// that value is assigned under the per-org version lock held until commit, so
/// replaying strictly after it includes events from transactions that started
/// earlier but committed after the snapshot.
pub async fn latest_outbox_event_id(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Option<Uuid>> {
    let id = sqlx::query_scalar!(
        r#"SELECT id FROM outbox_events
           WHERE org_id = $1 AND bootstrap_version IS NOT NULL
           ORDER BY bootstrap_version DESC
           LIMIT 1"#,
        org_id
    )
    .fetch_optional(&mut *conn)
    .await?;
    Ok(id)
}

/// One active staff member's name-only projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaffNameRow {
    pub id: Uuid,
    pub display_name: String,
}

/// Active staff names, ordered for a picker. `limit + 1` is fetched so the
/// caller can report `truncated` without a second count query.
pub async fn list_staff_names(
    conn: &mut PgConnection,
    org_id: Uuid,
    limit: i64,
) -> DbResult<(Vec<StaffNameRow>, bool)> {
    let rows = sqlx::query!(
        r#"SELECT id, display_name FROM users
           WHERE org_id = $1 AND is_active
           ORDER BY display_name, id
           LIMIT $2"#,
        org_id,
        limit + 1
    )
    .fetch_all(&mut *conn)
    .await?;
    let truncated = rows.len() as i64 > limit;
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(|row| StaffNameRow {
            id: row.id,
            display_name: row.display_name,
        })
        .collect();
    Ok((items, truncated))
}

/// One client's directory entry (id + name only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientNameRow {
    pub id: Uuid,
    pub name: String,
}

/// The caller-visible client directory, one bounded page.
///
/// Visibility matches the record read: a client restricted to named users is
/// invisible to everyone else (admins included in `ClientVisibility.is_admin`).
/// `limit + 1` rows are fetched so `next_offset` is known without a count.
pub async fn list_visible_client_page(
    conn: &mut PgConnection,
    org_id: Uuid,
    visibility: ClientVisibility,
    limit: i64,
    offset: i64,
) -> DbResult<(Vec<ClientNameRow>, Option<i64>)> {
    let user_id = visibility.user_id.to_string();
    let rows = sqlx::query!(
        r#"SELECT id, name FROM clients
           WHERE org_id = $1
             AND (jsonb_array_length(restricted_to) = 0
                  OR restricted_to ? $2::text
                  OR $3)
           ORDER BY name, id
           LIMIT $4 OFFSET $5"#,
        org_id,
        user_id.as_str(),
        visibility.is_admin,
        limit + 1,
        offset
    )
    .fetch_all(&mut *conn)
    .await?;
    let has_more = rows.len() as i64 > limit;
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(|row| ClientNameRow {
            id: row.id,
            name: row.name,
        })
        .collect();
    let next_offset = has_more.then(|| offset + limit);
    Ok((items, next_offset))
}

/// Tickets the caller can see in the rail badge's open bucket: archived=false,
/// category in open / in_progress / waiting (the same three categories the
/// shell's badge used to request one by one).
///
/// Runtime query rather than `sqlx::query!` on purpose: the SQL embeds the
/// closed `owner_visible_clause` fragment, which carries its own bind
/// numbering; a macro cannot expand a `format!` string.
pub async fn open_ticket_count(
    conn: &mut PgConnection,
    org_id: Uuid,
    visibility: ClientVisibility,
) -> DbResult<i64> {
    let sql = format!(
        r#"SELECT count(*) AS c FROM tickets t
           WHERE t.org_id = $1 AND t.archived_at IS NULL
             AND t.category IN ('open', 'in_progress', 'waiting')
             {}"#,
        crate::tickets::owner_visible_clause(2, 3, "t")
    );
    let row: Option<(i64,)> = sqlx::query_as(&sql)
        .bind(org_id)
        .bind(visibility.user_id)
        .bind(visibility.is_admin)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|(c,)| c).unwrap_or(0))
}
