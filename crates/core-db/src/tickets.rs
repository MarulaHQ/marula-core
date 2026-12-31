//! Ticket queries: creation with number allocation, filtered lists, status
//! transitions, structured comments, and pre-close checklists.

use crate::{DbError, DbResult};
use core_domain::entities::{ChecklistItem, Ticket, TicketComment};
use core_domain::ids::TicketNumber;
use core_domain::status::{NoteKind, Priority, TicketStatusCategory};
use sqlx::{PgConnection, Postgres};
use uuid::Uuid;

fn parse_priority(s: &str) -> DbResult<Priority> {
    s.parse().map_err(|e: core_domain::DomainError| {
        DbError::Sql(sqlx::Error::Configuration(e.to_string().into()))
    })
}

/// Shared with the portal read path (`crate::portal`) so both surfaces
/// project identical Ticket shapes from raw rows.
pub(crate) fn row_to_ticket(row: sqlx::postgres::PgRow) -> Result<Ticket, sqlx::Error> {
    use sqlx::Row;
    Ok(Ticket {
        id: row.get("id"),
        org_id: row.get("org_id"),
        number: TicketNumber(row.get("number")),
        board_id: row.get("board_id"),
        status_id: row.get("status_id"),
        title: row.get("title"),
        body: row.get("body"),
        priority: row.get::<String, _>("priority").parse().map_err(
            |e: core_domain::DomainError| sqlx::Error::ColumnDecode {
                index: "priority".into(),
                source: Box::new(e),
            },
        )?,
        client_id: row.get("client_id"),
        site_id: row.get("site_id"),
        contact_id: row.get("contact_id"),
        assignee_id: row.get("assignee_id"),
        requester_id: row.get("requester_id"),
        category: row.get::<String, _>("category").parse().map_err(
            |e: core_domain::DomainError| sqlx::Error::ColumnDecode {
                index: "category".into(),
                source: Box::new(e),
            },
        )?,
        due_at: row.get("due_at"),
        resolved_at: row.get("resolved_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        merged_into_ticket_id: row.try_get("merged_into_ticket_id").unwrap_or(None),
        // Classification read-view (Wave 12 lane 6): try_get keeps callers
        // that project a narrower column list (portal surfaces) working —
        // they simply report unclassified.
        type_id: row.try_get("type_id").unwrap_or(None),
        category_id: row.try_get("category_id").unwrap_or(None),
        archived_at: row.try_get("archived_at").unwrap_or(None),
    })
}

const TICKET_COLS: &str = "id, org_id, number, board_id, status_id, title, body, priority, \
     client_id, site_id, contact_id, assignee_id, requester_id, category, due_at, \
     resolved_at, created_at, updated_at, merged_into_ticket_id, type_id, category_id, \
     archived_at";

/// The ledger's lean row: an explicit column list without the body, the
/// requester, the resolution time or the custom-field values, plus the two
/// display names the ledger otherwise fetched as whole directories.
const TICKET_SUMMARY_COLS: &str = "id, number, title, board_id, category, priority, \
     client_id, contact_id, assignee_id, type_id, due_at, created_at, updated_at, \
     merged_into_ticket_id, archived_at, \
     (SELECT c.name FROM clients c \
       WHERE c.id = tickets.client_id AND c.org_id = tickets.org_id) AS client_name, \
     (SELECT u.display_name FROM users u \
       WHERE u.id = tickets.assignee_id AND u.org_id = tickets.org_id) AS assignee_name";

/// One row of the summary projection: [`Ticket`]'s ledger-visible fields and
/// no body, with the client and assignee names resolved in the same statement.
#[derive(Debug, Clone)]
pub struct TicketSummary {
    pub id: Uuid,
    pub number: String,
    pub title: String,
    pub board_id: Uuid,
    pub category: TicketStatusCategory,
    pub priority: Priority,
    pub client_id: Option<Uuid>,
    pub client_name: Option<String>,
    pub contact_id: Option<Uuid>,
    pub assignee_id: Option<Uuid>,
    pub assignee_name: Option<String>,
    pub type_id: Option<Uuid>,
    pub due_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub merged_into_ticket_id: Option<Uuid>,
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn row_to_ticket_summary(row: sqlx::postgres::PgRow) -> Result<TicketSummary, sqlx::Error> {
    use sqlx::Row;
    Ok(TicketSummary {
        id: row.get("id"),
        number: row.get("number"),
        title: row.get("title"),
        board_id: row.get("board_id"),
        priority: row.get::<String, _>("priority").parse().map_err(
            |e: core_domain::DomainError| sqlx::Error::ColumnDecode {
                index: "priority".into(),
                source: Box::new(e),
            },
        )?,
        category: row.get::<String, _>("category").parse().map_err(
            |e: core_domain::DomainError| sqlx::Error::ColumnDecode {
                index: "category".into(),
                source: Box::new(e),
            },
        )?,
        client_id: row.get("client_id"),
        client_name: row.get("client_name"),
        contact_id: row.get("contact_id"),
        assignee_id: row.get("assignee_id"),
        assignee_name: row.get("assignee_name"),
        type_id: row.get("type_id"),
        due_at: row.get("due_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        merged_into_ticket_id: row.get("merged_into_ticket_id"),
        archived_at: row.get("archived_at"),
    })
}

pub struct NewTicket<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub number: &'a str,
    pub board_id: Uuid,
    pub status_id: Uuid,
    pub title: &'a str,
    pub body: Option<&'a str>,
    pub priority: Priority,
    pub client_id: Option<Uuid>,
    pub site_id: Option<Uuid>,
    pub contact_id: Option<Uuid>,
    pub assignee_id: Option<Uuid>,
    pub requester_id: Option<Uuid>,
    pub due_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Insert + re-fetch (category comes from the board status row): takes a
/// connection so it can run inside the caller's transaction.
pub async fn insert_ticket(conn: &mut PgConnection, t: NewTicket<'_>) -> DbResult<Ticket> {
    let row = sqlx::query!(
        r#"INSERT INTO tickets (id, org_id, number, board_id, status_id, title, body,
                                priority, client_id, site_id, contact_id, assignee_id,
                                requester_id, category, due_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,
                   (SELECT category FROM board_statuses WHERE id = $5), $14)
           RETURNING id"#,
        t.id,
        t.org_id,
        t.number,
        t.board_id,
        t.status_id,
        t.title,
        t.body,
        t.priority.as_str(),
        t.client_id,
        t.site_id,
        t.contact_id,
        t.assignee_id,
        t.requester_id,
        t.due_at,
    )
    .fetch_one(&mut *conn)
    .await?;
    get_ticket(&mut *conn, t.org_id, row.id).await
}

pub async fn get_ticket<'e, E>(executor: E, org_id: Uuid, id: Uuid) -> DbResult<Ticket>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!("SELECT {TICKET_COLS} FROM tickets WHERE org_id = $1 AND id = $2");
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(executor)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(row_to_ticket(row)?)
}

pub async fn get_ticket_by_number<'e, E>(
    executor: E,
    org_id: Uuid,
    number: &str,
) -> DbResult<Ticket>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!("SELECT {TICKET_COLS} FROM tickets WHERE org_id = $1 AND number = $2");
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(number)
        .fetch_optional(executor)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(row_to_ticket(row)?)
}

/// Archives or restores a ticket. Archived tickets stay readable by id so
/// links, history and invoices keep resolving; lists and boards hide them
/// until the archive view asks. `COALESCE` keeps the first archive instant.
pub async fn set_ticket_archived(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    archived: bool,
) -> DbResult<()> {
    let res = sqlx::query(
        r#"UPDATE tickets
              SET archived_at = CASE WHEN $3 THEN COALESCE(archived_at, now()) ELSE NULL END,
                  updated_at = now()
            WHERE org_id = $1 AND id = $2"#,
    )
    .bind(org_id)
    .bind(id)
    .bind(archived)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

/// Keyset anchor (Wave 15 lane 3): the sort-key values of the last row of
/// the previous page. The list order is
/// `(priority_rank, due_at NULLS LAST, created_at, id)`; the cursor is the
/// prior row's tuple and the query resumes strictly after it, so page N
/// never rescans the skipped rows the way `offset` does.
///
/// `due_at` is nullable and sorts NULLS LAST, so the predicate is built
/// case-wise (row comparisons cannot express the NULL-last ordering);
/// see [`list_tickets`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TicketCursor {
    /// The last page's final row's priority rank (p1=0..p4=3), same
    /// `CASE` expression the ORDER BY uses.
    pub priority_rank: i32,
    pub due_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Final tiebreaker; required for a stable keyset because
    /// `(due_at, created_at)` may collide.
    pub id: Uuid,
}

/// Whose client restrictions apply to a read: the caller's user id plus the
/// owner/admin bypass. `None` at a call site means "no visibility gate" —
/// system paths keep their statement byte-identical (see
/// [`crate::capacity::page1_explain_sql`], which fills binds only up to `$8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientVisibility {
    pub user_id: Uuid,
    pub is_admin: bool,
}

/// The restriction clause over the joined client row, in two forms. A row with
/// no client is org-level and always visible; a `client_id` whose row is gone
/// stays visible too, so a dangling reference never hides a record. Bind
/// slots are passed in because each statement has its own numbering.
pub(crate) fn owner_visible_clause(user_bind: i32, admin_bind: i32, client_alias: &str) -> String {
    format!(
        "AND ({client_alias}.client_id IS NULL OR NOT EXISTS ( \
             SELECT 1 FROM clients c \
              WHERE c.id = {client_alias}.client_id AND c.org_id = {client_alias}.org_id \
                AND jsonb_array_length(c.restricted_to) > 0 \
                AND NOT (c.restricted_to ? ${user_bind}::text) \
                AND NOT ${admin_bind}))"
    )
}

/// The list filter, and `Clone` because the route reads the page AND its
/// denominator from one transaction: the rows first, then the count over the
/// same filter.
#[derive(Clone)]
pub struct TicketFilter {
    pub board_id: Option<Uuid>,
    pub assignee_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub category: Option<TicketStatusCategory>,
    pub priority: Option<Priority>,
    /// Tag filter (Wave 11 lane 9): tickets carrying EVERY tag in the
    /// set (AND semantics across ids); None/empty disables the clause.
    pub tag_ids: Option<Vec<Uuid>>,
    /// Archived tickets are hidden by default; a staff list may ask for
    /// them (the archive view). Every other surface leaves this false.
    pub include_archived: bool,
    /// Only tickets with no assignee — the ledger's "Unassigned" view.
    /// `assignee_id` and this are the two ends of one axis: a caller that
    /// sets both is a mistake the route rejects, and the SQL treats `$3` as
    /// the requested assignee either way.
    pub unassigned: bool,
    /// Only archived tickets — the ledger's "Archive" view. `include_archived`
    /// widens the page to both halves; this narrows it to the archived one, so
    /// the two are not contradictory when both arrive.
    pub archived_only: bool,
    pub limit: i64,
    pub offset: i64,
    /// Keyset anchor; when set, `offset` is ignored (the two mechanisms
    /// answer different callers — cursor pages ride the O(log) resume,
    /// offset stays for legacy clients).
    pub cursor: Option<TicketCursor>,
}

const PRIORITY_RANK: &str =
    "(CASE priority WHEN 'p1' THEN 0 WHEN 'p2' THEN 1 WHEN 'p3' THEN 2 ELSE 3 END)";

/// The assignee predicate, as one of two literal shapes.
///
/// The ledger's "Unassigned" view is a server filter rather than a pass over a
/// page of everybody's rows, and `IS NOT DISTINCT FROM $3` is what keeps `$3`
/// referenced in that shape too: one bind list serves every filter combination,
/// so the page and count statements never renumber.
fn assignee_clause(f: &TicketFilter) -> &'static str {
    if f.unassigned {
        "AND assignee_id IS NOT DISTINCT FROM $3"
    } else {
        "AND ($3::uuid IS NULL OR assignee_id = $3)"
    }
}

/// The archive predicate. `archived_only` is the ledger's "Archive" view;
/// `include_archived` widens the page to both halves; the default hides them.
fn archive_clause(f: &TicketFilter) -> &'static str {
    if f.archived_only {
        "AND archived_at IS NOT NULL"
    } else if f.include_archived {
        ""
    } else {
        "AND archived_at IS NULL"
    }
}

pub async fn list_tickets<'e, E>(
    executor: E,
    org_id: Uuid,
    f: TicketFilter,
) -> DbResult<Vec<Ticket>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    list_tickets_visible(executor, org_id, f, None).await
}

/// [`list_tickets`] with the client-visibility gate. The predicate rides the
/// page statement itself, before `LIMIT`, so a restricted client's rows cannot
/// shorten the page the caller receives.
pub async fn list_tickets_visible<'e, E>(
    executor: E,
    org_id: Uuid,
    f: TicketFilter,
    visibility: Option<ClientVisibility>,
) -> DbResult<Vec<Ticket>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = page_sql_visible(&f, visibility);
    let rows = bind_page(&sql, org_id, &f, visibility)
        .fetch_all(executor)
        .await?;
    Ok(rows
        .into_iter()
        .map(row_to_ticket)
        .collect::<Result<_, _>>()?)
}

/// [`list_tickets_visible`] for the opt-in summary projection: the same
/// WHERE, ordering, bind list and visibility gate, selecting
/// [`TICKET_SUMMARY_COLS`] instead of the whole row.
pub async fn list_ticket_summaries_visible<'e, E>(
    executor: E,
    org_id: Uuid,
    f: TicketFilter,
    visibility: Option<ClientVisibility>,
) -> DbResult<Vec<TicketSummary>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = page_sql_select(TICKET_SUMMARY_COLS, &f, visibility);
    let rows = bind_page(&sql, org_id, &f, visibility)
        .fetch_all(executor)
        .await?;
    Ok(rows
        .into_iter()
        .map(row_to_ticket_summary)
        .collect::<Result<_, _>>()?)
}

/// The page binds, shared by the full and summary projections so the two
/// statements cannot drift in parameter order.
///
/// Runtime query rather than `sqlx::query!` on purpose: the statement is
/// assembled from the closed predicate fragments in `page_sql`, which a macro
/// cannot expand.
fn bind_page<'q>(
    sql: &'q str,
    org_id: Uuid,
    f: &TicketFilter,
    visibility: Option<ClientVisibility>,
) -> sqlx::query::Query<'q, Postgres, sqlx::postgres::PgArguments> {
    let mut query = sqlx::query(sql)
        .bind(org_id)
        .bind(f.board_id)
        .bind(f.assignee_id)
        .bind(f.client_id)
        .bind(f.category.map(|c| c.as_str().to_string()))
        .bind(f.priority.map(|p| p.as_str().to_string()))
        .bind(f.limit)
        .bind(f.offset)
        .bind(f.tag_ids.clone().unwrap_or_default())
        .bind(f.cursor.map(|c| c.priority_rank))
        .bind(f.cursor.and_then(|c| c.due_at))
        .bind(f.cursor.map(|c| c.created_at))
        .bind(f.cursor.map(|c| c.id));
    if let Some(visibility) = visibility {
        query = query
            .bind(visibility.user_id.to_string())
            .bind(visibility.is_admin);
    }
    query
}

/// The page statement for a filter, with `$1..$13` binds.
///
/// Split out of [`list_tickets`] so the statement can be explained without a
/// second copy of it: [`crate::capacity`] fills the page-1 binds with literals
/// and hands this SAME text to `ops.explain_plan`, so a change to the sort or
/// the predicate moves the plan signal with it. A copied string is how an
/// EXPLAIN starts measuring a query nobody runs.
pub(crate) fn page_sql(f: &TicketFilter) -> String {
    page_sql_visible(f, None)
}

/// [`page_sql`] plus the optional client-visibility clause, which takes binds
/// `$14`/`$15`. `None` leaves the statement byte-identical to the plan probe's.
fn page_sql_visible(f: &TicketFilter, visibility: Option<ClientVisibility>) -> String {
    page_sql_select(TICKET_COLS, f, visibility)
}

/// The page statement over a chosen select list: the full row for
/// [`page_sql_visible`], or [`TICKET_SUMMARY_COLS`] for the summary
/// projection. Everything from `FROM` onward is shared so the two shapes
/// cannot disagree on predicates, ordering or binds.
fn page_sql_select(select: &str, f: &TicketFilter, visibility: Option<ClientVisibility>) -> String {
    // Tag clause (lane 9): semi-join against ticket_tags, $9. Built as a
    // literal fragment + bound array — no value interpolation, so the
    // injection surface stays exactly the bind parameter.
    let tag_clause = if f.tag_ids.as_ref().is_some_and(|v| !v.is_empty()) {
        crate::tags::tag_filter_sql(9)
    } else {
        String::new()
    };
    // Archive and assignee visibility (0228, and the ledger's view filters):
    // literals, not binds, because `capacity` hands this same text to EXPLAIN
    // with literals.
    let archived_clause = archive_clause(f);
    let assignee_clause = assignee_clause(f);
    // Keyset resume (Wave 15 lane 3): strictly-after predicate over the
    // full sort tuple. `due_at` sorts NULLS LAST, which row-value
    // comparison cannot express, so the same-rank case is written
    // case-wise:
    //   - non-null due + non-null anchor due: tuple compare after anchor.
    //   - NULL due: sorts after every non-null due in the rank — always
    //     after a non-null anchor; after a null anchor only on a later
    //     (created_at, id).
    // Bind slots $10..$13 = anchor (rank, due_at, created_at, id); $9 is
    // the tag array the cursor may or may not sit behind.
    let keyset_clause = match f.cursor {
        None => String::new(),
        Some(_) => format!(
            r#"AND ({pr} > $10::int
                 OR ({pr} = $10::int
                     AND ((due_at IS NOT NULL AND $11 IS NOT NULL
                           AND (due_at, created_at, id) > ($11, $12, $13))
                          OR (due_at IS NULL
                              AND ($11 IS NOT NULL
                                   OR (created_at, id) > ($12, $13))))))"#,
            pr = PRIORITY_RANK
        ),
    };
    // Visibility binds ride after the keyset's, so the statement keeps its
    // numbering whether or not the walk is a cursor page.
    let visibility_clause = visibility
        .map(|_| owner_visible_clause(14, 15, "tickets"))
        .unwrap_or_default();
    // The `id` tiebreaker makes the total order deterministic so the
    // cursor resume is exact even on (due_at, created_at) collisions.
    format!(
        r#"SELECT {select} FROM tickets
           WHERE org_id = $1
             AND ($2::uuid IS NULL OR board_id = $2)
             {assignee_clause}
             AND ($4::uuid IS NULL OR client_id = $4)
             AND ($5::text IS NULL OR category = $5)
             AND ($6::text IS NULL OR priority = $6)
             {tag_clause}
             {archived_clause}
             {keyset_clause}
             {visibility_clause}
           ORDER BY
             {PRIORITY_RANK},
             due_at NULLS LAST, created_at, id
           LIMIT $7 OFFSET $8"#
    )
}

/// How far the default denominator scans before it reports "at least this
/// many". The footer only needs to know which order of magnitude a queue is
/// in; counting the rest of a large org's tickets is a second full scan for a
/// number nobody reads past the first comma.
pub const TICKET_COUNT_CAP: i64 = 1_000;

/// A possibly-capped ticket count. `capped` says the real number is at least
/// `total`; it is false only when the whole predicate was counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TicketCount {
    pub total: i64,
    pub capped: bool,
}

fn ticket_count_from(n: i64, cap: i64) -> TicketCount {
    TicketCount {
        total: n.min(cap),
        capped: n > cap,
    }
}

/// The filter's whole denominator, the `x-total-count` the list footer reads
/// ("shown N of M"). The predicate matches [`page_sql`]'s WHERE exactly, minus
/// the keyset resume and the page's own LIMIT/OFFSET, so page and total agree.
/// The count stops at [`TICKET_COUNT_CAP`] unless `exact` is asked for: a
/// capped count is one index pass, not a second scan of the whole result.
/// String fragments are literals only — the values stay bound. Runtime query
/// rather than `sqlx::query!` on purpose: the statement is assembled from the
/// closed predicate fragments in `count_sql`, which a macro cannot expand.
pub async fn count_tickets<'e, E>(
    executor: E,
    org_id: Uuid,
    f: &TicketFilter,
    exact: bool,
) -> DbResult<TicketCount>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    count_tickets_visible(executor, org_id, f, None, exact).await
}

/// [`count_tickets`] with the same client-visibility gate the page applies, so
/// the footer's denominator and the rows agree. Runtime query rather than
/// `sqlx::query!` on purpose: `count_sql` is a closed fragment assembly.
pub async fn count_tickets_visible<'e, E>(
    executor: E,
    org_id: Uuid,
    f: &TicketFilter,
    visibility: Option<ClientVisibility>,
    exact: bool,
) -> DbResult<TicketCount>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = count_sql(f, visibility, exact);
    let mut query = sqlx::query_as::<_, (i64,)>(&sql)
        .bind(org_id)
        .bind(f.board_id)
        .bind(f.assignee_id)
        .bind(f.client_id)
        .bind(f.category.map(|c| c.as_str().to_string()))
        .bind(f.priority.map(|p| p.as_str().to_string()))
        .bind(f.tag_ids.clone().unwrap_or_default());
    if let Some(visibility) = visibility {
        query = query
            .bind(visibility.user_id.to_string())
            .bind(visibility.is_admin);
    }
    let row = query.fetch_one(executor).await?;
    Ok(if exact {
        TicketCount {
            total: row.0,
            capped: false,
        }
    } else {
        ticket_count_from(row.0, TICKET_COUNT_CAP)
    })
}

/// The count statement for a filter, with its own bind numbering.
///
/// Split out so the page and the footer cannot drift apart: a test asserts
/// both statements carry the same assignee and archive predicate, and the
/// count's numbering is checked by construction rather than by reading.
pub(crate) fn count_sql(
    f: &TicketFilter,
    visibility: Option<ClientVisibility>,
    exact: bool,
) -> String {
    // Count numbers its own binds: the tag array is `$7`, so visibility takes
    // `$8`/`$9` here rather than the page statement's `$14`/`$15`.
    let tag_clause = if f.tag_ids.as_ref().is_some_and(|v| !v.is_empty()) {
        // The count binds the tag array seventh; its clause must say so, or
        // the statement asks for a parameter the bind list never supplies.
        crate::tags::tag_filter_sql(7)
    } else {
        String::new()
    };
    let archived_clause = archive_clause(f);
    // Same two shapes as the page statement, so the footer's denominator
    // answers the same set the rows came from.
    let assignee_clause = assignee_clause(f);
    let visibility_clause = visibility
        .map(|_| owner_visible_clause(8, 9, "tickets"))
        .unwrap_or_default();
    let predicate = format!(
        r#"WHERE org_id = $1
             AND ($2::uuid IS NULL OR board_id = $2)
             {assignee_clause}
             AND ($4::uuid IS NULL OR client_id = $4)
             AND ($5::text IS NULL OR category = $5)
             AND ($6::text IS NULL OR priority = $6)
             {tag_clause}
             {archived_clause}
             {visibility_clause}"#
    );
    if exact {
        format!("SELECT count(*) FROM tickets {predicate}")
    } else {
        // `cap + 1` distinguishes "exactly cap" from "more than cap" without
        // counting the rest of the predicate.
        format!(
            "SELECT count(*) FROM (SELECT 1 FROM tickets {predicate} LIMIT {}) capped",
            TICKET_COUNT_CAP + 1
        )
    }
}

/// Tickets for a user's my-work view: assigned to them, not closed, across
/// all boards, priority-ordered.
pub async fn my_work<'e, E>(
    executor: E,
    org_id: Uuid,
    user_id: Uuid,
    limit: i64,
) -> DbResult<Vec<Ticket>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        r#"SELECT {TICKET_COLS} FROM tickets
           WHERE org_id = $1 AND assignee_id = $2 AND category <> 'closed'
             AND archived_at IS NULL
           ORDER BY
             CASE priority WHEN 'p1' THEN 0 WHEN 'p2' THEN 1 WHEN 'p3' THEN 2 ELSE 3 END,
              due_at NULLS LAST, created_at
            LIMIT $3"#
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(user_id)
        .bind(limit)
        .fetch_all(executor)
        .await?;
    Ok(rows
        .into_iter()
        .map(row_to_ticket)
        .collect::<Result<_, _>>()?)
}

/// One cross-board my-work row: the ticket plus the
/// annotations the Today queue renders — client name (squared tag), source
/// board/status labels, and the effective due instant.
#[derive(Debug, Clone)]
pub struct MyWorkRow {
    pub ticket: Ticket,
    pub client_name: Option<String>,
    pub board_name: String,
    pub status_name: String,
    /// SLA resolution deadline when a state row exists; `None` means the
    /// seam is open for that ticket (no policy/state yet) and only
    /// `ticket.due_at` carries a deadline.
    pub sla_resolution_due: Option<chrono::DateTime<chrono::Utc>>,
}

fn my_work_row_from(row: sqlx::postgres::PgRow) -> DbResult<MyWorkRow> {
    use sqlx::Row;
    let client_name: Option<String> = row.try_get("client_name").ok();
    let board_name: String = row.try_get("board_name").map_err(|_| {
        DbError::Sql(sqlx::Error::ColumnDecode {
            index: "board_name".into(),
            source: "missing board name join".into(),
        })
    })?;
    let status_name: String = row.try_get("status_name").map_err(|_| {
        DbError::Sql(sqlx::Error::ColumnDecode {
            index: "status_name".into(),
            source: "missing status name join".into(),
        })
    })?;
    let sla_resolution_due: Option<chrono::DateTime<chrono::Utc>> =
        row.try_get("sla_resolution_due").ok();
    Ok(MyWorkRow {
        ticket: row_to_ticket(row)?,
        client_name,
        board_name,
        status_name,
        sla_resolution_due,
    })
}

/// Cross-board my-work queue: assigned to me, not closed, across ALL org
/// boards. Ordering contract: priority rank first, then the earliest of
/// SLA `resolution_due` / manual `due_at` (NULLS LAST), then creation.
/// The SLA join is a LEFT JOIN — tickets without state rows still appear,
/// ordered by priority + due_at alone (the seam stays honest if the
/// sla-engine lane reshapes `ticket_sla_state`).
pub async fn my_work_annotated<'e, E>(
    executor: E,
    org_id: Uuid,
    user_id: Uuid,
    limit: i64,
) -> DbResult<Vec<MyWorkRow>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    my_work_annotated_scoped(executor, org_id, user_id, limit, None).await
}

/// [`my_work_annotated`] with the client-visibility gate applied in SQL, so a
/// restricted client's tickets never consume one of the queue's 100 slots.
pub async fn my_work_annotated_scoped<'e, E>(
    executor: E,
    org_id: Uuid,
    user_id: Uuid,
    limit: i64,
    visibility: Option<ClientVisibility>,
) -> DbResult<Vec<MyWorkRow>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let cols = TICKET_COLS.replace(", ", ", t.");
    // The clients row is already LEFT JOINed for the annotation, so the gate
    // reads it directly: a NULL join (client missing) is visible, and an empty
    // list is org-wide.
    let visibility_clause = if visibility.is_some() {
        "AND (t.client_id IS NULL OR c.id IS NULL \
              OR jsonb_array_length(c.restricted_to) = 0 \
              OR c.restricted_to ? $4::text OR $5)"
    } else {
        ""
    };
    let sql = format!(
        r#"SELECT t.{cols},
                  c.name  AS client_name,
                  b.name  AS board_name,
                  st.name AS status_name,
                  s.resolution_due AS sla_resolution_due
           FROM tickets t
           LEFT JOIN clients c ON c.id = t.client_id
           LEFT JOIN boards b ON b.id = t.board_id
           LEFT JOIN board_statuses st ON st.id = t.status_id
           LEFT JOIN ticket_sla_state s ON s.ticket_id = t.id
           WHERE t.org_id = $1 AND t.assignee_id = $2 AND t.category <> 'closed'
             AND t.archived_at IS NULL
             {visibility_clause}
           ORDER BY
             CASE t.priority WHEN 'p1' THEN 0 WHEN 'p2' THEN 1 WHEN 'p3' THEN 2 ELSE 3 END,
             COALESCE(s.resolution_due, t.due_at) NULLS LAST,
             t.created_at
           LIMIT $3"#
    );
    let mut query = sqlx::query(&sql).bind(org_id).bind(user_id).bind(limit);
    if let Some(visibility) = visibility {
        query = query
            .bind(visibility.user_id.to_string())
            .bind(visibility.is_admin);
    }
    let rows = query.fetch_all(executor).await?;
    rows.into_iter().map(my_work_row_from).collect()
}

/// CRUD unassigned tickets for the dispatch queue (the private build tracker 2.19): same
/// annotated shape and ordering as [`my_work_annotated`] — priority rank
/// first, then the earliest effective deadline — but the unassigned
/// filter replaces the per-user one, so a dispatcher sees exactly what
/// needs placing.
pub async fn unassigned_queue_annotated<'e, E>(
    executor: E,
    org_id: Uuid,
    limit: i64,
) -> DbResult<Vec<MyWorkRow>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let cols = TICKET_COLS.replace(", ", ", t.");
    let sql = format!(
        r#"SELECT t.{cols},
                  c.name  AS client_name,
                  b.name  AS board_name,
                  st.name AS status_name,
                  s.resolution_due AS sla_resolution_due
           FROM tickets t
           LEFT JOIN clients c ON c.id = t.client_id
           LEFT JOIN boards b ON b.id = t.board_id
           LEFT JOIN board_statuses st ON st.id = t.status_id
           LEFT JOIN ticket_sla_state s ON s.ticket_id = t.id
           WHERE t.org_id = $1 AND t.assignee_id IS NULL AND t.category <> 'closed'
             AND t.archived_at IS NULL
           ORDER BY
             CASE t.priority WHEN 'p1' THEN 0 WHEN 'p2' THEN 1 WHEN 'p3' THEN 2 ELSE 3 END,
             COALESCE(s.resolution_due, t.due_at) NULLS LAST,
             t.created_at
           LIMIT $2"#
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(limit)
        .fetch_all(executor)
        .await?;
    rows.into_iter().map(my_work_row_from).collect()
}

pub async fn update_status<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
    status_id: Uuid,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let res = sqlx::query!(
        r#"UPDATE tickets SET
             status_id = $3,
             category = (SELECT category FROM board_statuses WHERE id = $3),
             resolved_at = CASE
               WHEN (SELECT category FROM board_statuses WHERE id = $3) = 'closed'
                 AND resolved_at IS NULL THEN now()
               ELSE resolved_at END,
             updated_at = now()
           WHERE org_id = $1 AND id = $2"#,
        org_id,
        ticket_id,
        status_id
    )
    .execute(executor)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

/// Moves EVERY ticket in one status to another status, set-based.
///
/// This is the bulk sibling of [`update_status`] and mirrors its column
/// invariants exactly, because those are the denormalisation contract:
/// `status_id`, the `category` copy that filtering and sorting read, and the
/// one-shot `resolved_at` stamp when crossing into a closed category. A
/// caller that used a plain `UPDATE ... SET status_id` would leave `category`
/// stale and quietly break SLA and board arithmetic for every moved ticket.
///
/// Returns the ids that moved, newest last, so the caller can write one
/// timeline entry each. Set-based because a status may hold tens of thousands
/// of tickets and a per-ticket loop would hold the transaction open for
/// minutes.
pub async fn reassign_status_bulk(
    conn: &mut PgConnection,
    org_id: Uuid,
    from_status_id: Uuid,
    to_status_id: Uuid,
) -> DbResult<Vec<Uuid>> {
    let rows = sqlx::query(
        r#"UPDATE tickets SET
             status_id = $3,
             category = (SELECT category FROM board_statuses WHERE id = $3),
             resolved_at = CASE
               WHEN (SELECT category FROM board_statuses WHERE id = $3) = 'closed'
                 AND resolved_at IS NULL THEN now()
               ELSE resolved_at END,
             updated_at = now()
           WHERE org_id = $1 AND status_id = $2
           RETURNING id"#,
    )
    .bind(org_id)
    .bind(from_status_id)
    .bind(to_status_id)
    .fetch_all(&mut *conn)
    .await?;
    use sqlx::Row;
    Ok(rows.into_iter().map(|row| row.get("id")).collect())
}

/// Move a ticket to a different board with an explicit target status
/// (Wave 11 lane 3). The category re-derives from the TARGET board's
/// status row — the semantic-category binding lives on board_statuses,
/// never on the taxonomy trees (classification-only doctrine, §5).
/// `resolved_at` mirrors `update_status`: crossing into a closed-category
/// status stamps it once; leaving one keeps the original stamp.
pub async fn move_to_board<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
    new_board_id: Uuid,
    new_status_id: Uuid,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let res = sqlx::query!(
        r#"UPDATE tickets SET
             board_id = $3,
             status_id = $4,
             category = (SELECT category FROM board_statuses WHERE id = $4),
             resolved_at = CASE
               WHEN (SELECT category FROM board_statuses WHERE id = $4) = 'closed'
                 AND resolved_at IS NULL THEN now()
               ELSE resolved_at END,
             updated_at = now()
           WHERE org_id = $1 AND id = $2"#,
        org_id,
        ticket_id,
        new_board_id,
        new_status_id
    )
    .execute(executor)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub struct TicketPatch<'a> {
    pub title: Option<&'a str>,
    /// `Some(Some(text))` sets; `Some(None)` clears; `None` = no change.
    /// (IF7 reverts restore an absent body; JSON patches keep the legacy
    /// null-means-unchanged surface via `.map(Some)`.)
    pub body: Option<Option<&'a str>>,
    pub priority: Option<Priority>,
    pub assignee_id: Option<Option<Uuid>>,
    pub client_id: Option<Option<Uuid>>,
    pub site_id: Option<Option<Uuid>>,
    pub contact_id: Option<Option<Uuid>>,
    pub due_at: Option<Option<chrono::DateTime<chrono::Utc>>>,
    /// Classification (Wave 11 lane 3): `Some(Some(id))` sets; `Some(None)`
    /// clears; `None` = no change. The caller validates org membership and
    /// retired-ness (classification-only doctrine: behavior-neutral).
    pub type_id: Option<Option<Uuid>>,
    pub category_id: Option<Option<Uuid>>,
}

/// Dynamic patch via QueryBuilder (injection-safe: every value is push_bind).
/// `Some(None)` clears a nullable column; `None` leaves it untouched.
pub async fn update_ticket<'e, E>(
    executor: E,
    org_id: Uuid,
    id: Uuid,
    p: TicketPatch<'_>,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let mut q = sqlx::QueryBuilder::new("UPDATE tickets SET updated_at = now()");
    if let Some(v) = p.title {
        q.push(", title = ").push_bind(v.to_string());
    }
    if let Some(v) = p.body {
        // Option<&str> encodes SQL NULL for None (clear), the text
        // otherwise.
        q.push(", body = ").push_bind(v);
    }
    if let Some(v) = p.priority {
        q.push(", priority = ").push_bind(v.as_str().to_string());
    }
    if let Some(v) = p.assignee_id {
        q.push(", assignee_id = ").push_bind(v);
    }
    if let Some(v) = p.client_id {
        q.push(", client_id = ").push_bind(v);
    }
    if let Some(v) = p.site_id {
        q.push(", site_id = ").push_bind(v);
    }
    if let Some(v) = p.contact_id {
        q.push(", contact_id = ").push_bind(v);
    }
    if let Some(v) = p.due_at {
        q.push(", due_at = ").push_bind(v);
    }
    if let Some(v) = p.type_id {
        q.push(", type_id = ").push_bind(v);
    }
    if let Some(v) = p.category_id {
        q.push(", category_id = ").push_bind(v);
    }
    q.push(" WHERE org_id = ")
        .push_bind(org_id)
        .push(" AND id = ")
        .push_bind(id);
    let res = q.build().execute(executor).await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

/// Inserts a ticket comment. `workflow_meta` is the machine-provenance
/// payload for server-composed workflow appends (migration 0080) — None
/// for user-written notes.
#[allow(clippy::too_many_arguments)]
/// The comment write, as ONE parameter object (Wave 18 lane 2b: the
/// `too_many_arguments` clippy fix — every caller names its fields).
pub struct NewTicketComment<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub ticket_id: Uuid,
    pub author_id: Option<Uuid>,
    pub kind: NoteKind,
    pub body: &'a str,
    pub workflow_meta: Option<&'a serde_json::Value>,
}

pub async fn insert_comment<'e, E>(executor: E, c: NewTicketComment<'_>) -> DbResult<TicketComment>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let NewTicketComment {
        id,
        org_id,
        ticket_id,
        author_id,
        kind,
        body,
        workflow_meta,
    } = c;
    let row = sqlx::query!(
        r#"INSERT INTO ticket_comments (id, org_id, ticket_id, author_id, kind, body, workflow_meta)
           VALUES ($1, $2, $3, $4, $5, $6, $7)
           RETURNING id, org_id, ticket_id, author_id, kind, body, workflow_meta, created_at, updated_at"#,
        id,
        org_id,
        ticket_id,
        author_id,
        kind.as_str(),
        body,
        workflow_meta
    )
    .fetch_one(executor)
    .await?;
    Ok(TicketComment {
        id: row.id,
        org_id: row.org_id,
        ticket_id: row.ticket_id,
        author_id: row.author_id,
        kind: row.kind.parse().map_err(|e: core_domain::DomainError| {
            DbError::Sql(sqlx::Error::Configuration(e.to_string().into()))
        })?,
        body: row.body,
        created_at: row.created_at,
        // The column is NOT NULL since 0177; the entity keeps the optional
        // shape so the payload does not change under clients that already read it.
        updated_at: Some(row.updated_at),
        workflow_meta: row.workflow_meta,
    })
}

/// Fetches one comment by id — the search indexer's refetch path.
pub async fn get_comment<'e, E>(executor: E, org_id: Uuid, id: Uuid) -> DbResult<TicketComment>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let row = sqlx::query!(
        r#"SELECT id, org_id, ticket_id, author_id, kind, body, workflow_meta, created_at, updated_at
           FROM ticket_comments WHERE org_id = $1 AND id = $2"#,
        org_id,
        id
    )
    .fetch_optional(executor)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(TicketComment {
        id: row.id,
        org_id: row.org_id,
        ticket_id: row.ticket_id,
        author_id: row.author_id,
        kind: row.kind.parse().map_err(|e: core_domain::DomainError| {
            DbError::Sql(sqlx::Error::Configuration(e.to_string().into()))
        })?,
        body: row.body,
        created_at: row.created_at,
        // The column is NOT NULL since 0177; the entity keeps the optional
        // shape so the payload does not change under clients that already read it.
        updated_at: Some(row.updated_at),
        workflow_meta: row.workflow_meta,
    })
}

pub async fn list_comments<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
    kinds: Option<&[NoteKind]>,
) -> DbResult<Vec<TicketComment>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let kind_strs: Option<Vec<String>> =
        kinds.map(|ks| ks.iter().map(|k| k.as_str().to_string()).collect());
    let rows = sqlx::query!(
        r#"SELECT id, org_id, ticket_id, author_id, kind, body, workflow_meta, created_at, updated_at
           FROM ticket_comments
           WHERE org_id = $1 AND ticket_id = $2
             AND ($3::text[] IS NULL OR kind = ANY($3))
           ORDER BY created_at"#,
        org_id,
        ticket_id,
        kind_strs.as_deref()
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(TicketComment {
                id: row.id,
                org_id: row.org_id,
                ticket_id: row.ticket_id,
                author_id: row.author_id,
                kind: row.kind.parse().map_err(|e: core_domain::DomainError| {
                    DbError::Sql(sqlx::Error::Configuration(e.to_string().into()))
                })?,
                body: row.body,
                created_at: row.created_at,
                updated_at: Some(row.updated_at),
                workflow_meta: row.workflow_meta,
            })
        })
        .collect()
}

/// Client-facing comment read (portal v1 will consume this): the kind
/// whitelist comes from the pure domain policy (`notes::visible_kinds`),
/// so the query layer and the policy layer cannot drift apart. There is no
/// parameter that can widen this to staff-only kinds.
pub async fn list_client_visible_comments<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
) -> DbResult<Vec<TicketComment>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    list_comments(
        executor,
        org_id,
        ticket_id,
        Some(core_domain::notes::visible_kinds(
            core_domain::notes::NoteAudience::Portal,
        )),
    )
    .await
}

// --- checklist -------------------------------------------------------------

pub async fn add_checklist_item<'e, E>(
    executor: E,
    id: Uuid,
    org_id: Uuid,
    ticket_id: Uuid,
    text: &str,
    sort_order: i32,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO checklist_items (id, org_id, ticket_id, text, sort_order)
           VALUES ($1, $2, $3, $4, $5)"#,
        id,
        org_id,
        ticket_id,
        text,
        sort_order
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Toggles one checklist item. `checked` semantics are UNCHANGED from
/// 0004; `na` is the shared not-applicable state (Wave 12 lane 6) —
/// mutually exclusive with `checked` (the API validates), and setting
/// either clears the other's stamps: an N-A item carries no checkmark
/// provenance, and unchecking clears it too.
pub async fn set_checklist_item<'e, E>(
    executor: E,
    org_id: Uuid,
    item_id: Uuid,
    checked: bool,
    na: bool,
    checked_by: Option<Uuid>,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let res = sqlx::query!(
        r#"UPDATE checklist_items SET checked = $3, na = $4,
             checked_by = CASE WHEN $3 AND NOT $4 THEN $5::uuid ELSE NULL END,
             checked_at = CASE WHEN $3 AND NOT $4 THEN now() ELSE NULL END
           WHERE org_id = $1 AND id = $2"#,
        org_id,
        item_id,
        checked,
        na,
        checked_by
    )
    .execute(executor)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn list_checklist<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
) -> DbResult<Vec<ChecklistItem>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let rows = sqlx::query!(
        r#"SELECT id, org_id, ticket_id, text, checked, na, sort_order, checked_by, checked_at,
                  template_item_id
            FROM checklist_items WHERE org_id = $1 AND ticket_id = $2 ORDER BY sort_order"#,
        org_id,
        ticket_id
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ChecklistItem {
            id: row.id,
            org_id: row.org_id,
            ticket_id: row.ticket_id,
            text: row.text,
            checked: row.checked,
            na: row.na,
            sort_order: row.sort_order,
            checked_by: row.checked_by,
            checked_at: row.checked_at,
            template_item_id: row.template_item_id,
        })
        .collect())
}

pub async fn parse_priority_or_err(s: &str) -> DbResult<Priority> {
    parse_priority(s)
}

/// Open tickets assigned to one staff user, for offboarding handover.
/// Runtime query assembled from the closed `TICKET_SUMMARY_COLS` fragment so
/// the projection matches the ledger; no user input enters the SQL text.
pub async fn open_for_assignee(
    conn: &mut PgConnection,
    org_id: Uuid,
    user_id: Uuid,
) -> DbResult<Vec<TicketSummary>> {
    let sql = format!(
        "SELECT {TICKET_SUMMARY_COLS} FROM tickets
          WHERE org_id = $1 AND assignee_id = $2
            AND category <> 'closed' AND archived_at IS NULL
          ORDER BY created_at DESC LIMIT 200"
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(user_id)
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(row_to_ticket_summary)
        .collect::<Result<Vec<_>, _>>()?)
}

/// Earliest staff-authored comment on a ticket: the real first response.
/// Runtime query: added with the wave-1 triage action after the pinned `.sqlx`
/// snapshot; prepared in the approved gate step.
pub async fn earliest_staff_comment(
    conn: &mut PgConnection,
    org_id: Uuid,
    ticket_id: Uuid,
) -> DbResult<Option<(Uuid, chrono::DateTime<chrono::Utc>)>> {
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT id, created_at FROM ticket_comments
          WHERE org_id = $1 AND ticket_id = $2 AND author_id IS NOT NULL
          ORDER BY created_at ASC, id ASC LIMIT 1",
    )
    .bind(org_id)
    .bind(ticket_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|r| (r.get("id"), r.get("created_at"))))
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    fn filter(include_archived: bool) -> TicketFilter {
        TicketFilter {
            board_id: None,
            assignee_id: None,
            client_id: None,
            category: None,
            priority: None,
            tag_ids: None,
            include_archived,
            unassigned: false,
            archived_only: false,
            limit: 50,
            offset: 0,
            cursor: None,
        }
    }

    #[test]
    fn ticket_page_hides_archived_unless_asked() {
        assert!(page_sql(&filter(false)).contains("AND archived_at IS NULL"));
        assert!(!page_sql(&filter(true)).contains("archived_at IS NULL"));
    }

    #[test]
    fn ticket_page_narrows_to_the_archived_half_for_the_archive_view() {
        let archived_view = TicketFilter {
            archived_only: true,
            ..filter(false)
        };
        let sql = page_sql(&archived_view);
        assert!(sql.contains("AND archived_at IS NOT NULL"));
        assert!(!sql.contains("AND archived_at IS NULL"));
    }

    #[test]
    fn ticket_page_filters_an_unassignee_in_sql_not_in_the_client() {
        let unassigned = TicketFilter {
            unassigned: true,
            ..filter(false)
        };
        let sql = page_sql(&unassigned);
        assert!(sql.contains("AND assignee_id IS NOT DISTINCT FROM $3"));
        // The two shapes are exclusive, so a page cannot ask for one person
        // AND the unassigned queue at the same time.
        assert!(!sql.contains("OR assignee_id = $3"));
    }

    #[test]
    fn the_count_answers_the_same_assignee_and_archive_predicates() {
        let view = TicketFilter {
            unassigned: true,
            archived_only: true,
            ..filter(false)
        };
        let page = page_sql(&view);
        let count = super::count_sql(&view, None, false);
        for clause in [
            "AND assignee_id IS NOT DISTINCT FROM $3",
            "AND archived_at IS NOT NULL",
        ] {
            assert!(page.contains(clause), "page lost {clause}");
            assert!(count.contains(clause), "count lost {clause}");
        }
    }

    #[test]
    fn the_default_count_is_bounded_and_exact_is_not() {
        let f = filter(false);
        let bounded = super::count_sql(&f, None, false);
        assert!(bounded.contains("LIMIT 1001"));
        let exact = super::count_sql(&f, None, true);
        assert!(!exact.contains("LIMIT"));
        assert!(exact.contains("SELECT count(*) FROM tickets"));
    }

    #[test]
    fn a_count_past_the_cap_reports_capped_at_the_cap() {
        assert_eq!(
            super::ticket_count_from(super::TICKET_COUNT_CAP, super::TICKET_COUNT_CAP),
            TicketCount {
                total: super::TICKET_COUNT_CAP,
                capped: false,
            }
        );
        assert_eq!(
            super::ticket_count_from(super::TICKET_COUNT_CAP + 1, super::TICKET_COUNT_CAP),
            TicketCount {
                total: super::TICKET_COUNT_CAP,
                capped: true,
            }
        );
    }

    #[test]
    fn the_summary_projection_omits_body_and_embeds_names() {
        let f = filter(false);
        let full = page_sql(&f);
        let summary = page_sql_select(super::TICKET_SUMMARY_COLS, &f, None);
        assert!(!summary.contains("body"));
        assert!(!summary.contains("requester_id"));
        assert!(summary.contains("AS client_name"));
        assert!(summary.contains("AS assignee_name"));
        // The predicate, ordering and limit are shared verbatim, so a
        // summary page can never be a different set of rows than a full one.
        let marker = " FROM tickets";
        assert_eq!(
            full.split(marker).nth(1),
            summary.split(marker).nth(1),
            "summary changed the predicate or ordering"
        );
    }
}
