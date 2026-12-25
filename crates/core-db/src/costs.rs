//! Ticket costs & expenses (Wave 11 lane 9, migration 0056): per-ticket
//! money lines and the invoicing-candidate feed.
//!
//! Purpose: persistence for the cost construct — cost-line CRUD (parts /
//! flat / other), expense entries, the billable flag, the consumption
//! marker (`invoice_line_id` = "billed once, ever"), and the candidate
//! feed the invoicing layer queries.
//!
//! Non-purpose: no invoice-line writing (Wave 9 invoicing owns its
//! schema; consumption marks through the twin columns), no currency
//! conversion, no tax math.

use crate::{DbError, DbResult};
use core_domain::entities::{CostLineKind, TicketCostLine, TicketExpense};
use sqlx::Postgres;
use uuid::Uuid;

// `quantity` is NUMERIC (migration 0056) while the entity carries f64; the
// explicit cast keeps the decode honest, same as the `fx_rate_used` alias
// below. Without it every list read panics on ColumnDecode (mismatched
// NUMERIC → FLOAT8).
const COST_COLS: &str = "id, org_id, ticket_id, project_id, kind, description, quantity::double precision AS quantity, unit_cost_minor, currency, billable, fx_rate_used::text AS fx_rate_used, fx_rate_date, fx_source, base_amount_minor, invoice_line_id, created_by, created_at, updated_at";
const EXPENSE_COLS: &str = "id, org_id, ticket_id, description, amount_minor, currency, billable, fx_rate_used::text AS fx_rate_used, fx_rate_date, fx_source, base_amount_minor, invoice_line_id, incurred_by, incurred_at, created_at, updated_at";

fn cost_line_from(row: sqlx::postgres::PgRow) -> DbResult<TicketCostLine> {
    use sqlx::Row;
    let kind: String = row.get("kind");
    Ok(TicketCostLine {
        id: row.get("id"),
        org_id: row.get("org_id"),
        ticket_id: row.get("ticket_id"),
        project_id: row.get("project_id"),
        kind: CostLineKind::parse(&kind).ok_or(DbError::NotFound)?,
        description: row.get("description"),
        quantity: row.get("quantity"),
        unit_cost_minor: row.get("unit_cost_minor"),
        currency: row.get("currency"),
        billable: row.get("billable"),
        fx_rate_used: row.get("fx_rate_used"),
        fx_rate_date: row.get("fx_rate_date"),
        fx_source: row.get("fx_source"),
        base_amount_minor: row.get("base_amount_minor"),
        invoice_line_id: row.get("invoice_line_id"),
        created_by: row.get("created_by"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn expense_from(row: sqlx::postgres::PgRow) -> DbResult<TicketExpense> {
    use sqlx::Row;
    Ok(TicketExpense {
        id: row.get("id"),
        org_id: row.get("org_id"),
        ticket_id: row.get("ticket_id"),
        description: row.get("description"),
        amount_minor: row.get("amount_minor"),
        currency: row.get("currency"),
        billable: row.get("billable"),
        fx_rate_used: row.get("fx_rate_used"),
        fx_rate_date: row.get("fx_rate_date"),
        fx_source: row.get("fx_source"),
        base_amount_minor: row.get("base_amount_minor"),
        invoice_line_id: row.get("invoice_line_id"),
        incurred_by: row.get("incurred_by"),
        incurred_at: row.get("incurred_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

pub async fn list_cost_lines<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
) -> DbResult<Vec<TicketCostLine>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "SELECT {COST_COLS} FROM ticket_cost_lines \
         WHERE org_id = $1 AND ticket_id = $2 ORDER BY created_at"
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(ticket_id)
        .fetch_all(executor)
        .await?;
    rows.into_iter().map(cost_line_from).collect()
}

pub async fn insert_cost_line<'e, E>(executor: E, line: &TicketCostLine) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    line.validate_parent()
        .map_err(|e| DbError::Conflict(e.to_string()))?;
    sqlx::query!(
        r#"INSERT INTO ticket_cost_lines
             (id, org_id, ticket_id, project_id, kind, description, quantity, unit_cost_minor,
              currency, billable, fx_rate_used, fx_rate_date, fx_source,
              base_amount_minor, created_by)
           VALUES ($1, $2, $3, $4, $5, $6, $7::double precision, $8, $9, $10, $11::text::numeric, $12, $13, $14, $15)"#,
        line.id,
        line.org_id,
        line.ticket_id,
        line.project_id,
        line.kind.as_str(),
        line.description,
        line.quantity,
        line.unit_cost_minor,
        line.currency,
        line.billable,
        line.fx_rate_used,
        line.fx_rate_date,
        line.fx_source,
        line.base_amount_minor,
        line.created_by
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Patch editable fields; `quantity`/`unit_cost`/`billable` ride
/// Option<Option>. Billed lines (`invoice_line_id` set) refuse any
/// mutation — "billed once, ever" is enforced at the API surface too, but
/// the DB guard keeps a stale client honest. Returns NotFound when the
/// line is not in scope, `DbError::Conflict` when it is already billed.
pub async fn update_cost_line(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
    description: Option<&str>,
    quantity: Option<f64>,
    unit_cost_minor: Option<i64>,
    billable: Option<bool>,
) -> DbResult<()> {
    let billed = sqlx::query_scalar!(
        r#"SELECT (invoice_line_id IS NOT NULL) AS billed FROM ticket_cost_lines
           WHERE org_id = $1 AND id = $2 AND ticket_id IS NOT NULL"#,
        org_id,
        id
    )
    .fetch_optional(&mut *executor)
    .await?
    .ok_or(DbError::NotFound)?;
    if billed.unwrap_or(false) {
        return Err(DbError::Conflict("cost line already billed".into()));
    }
    let res = sqlx::query!(
        r#"UPDATE ticket_cost_lines SET
             description = COALESCE($3, description),
             quantity = COALESCE($4::double precision, quantity),
             unit_cost_minor = COALESCE($5, unit_cost_minor),
             billable = COALESCE($6, billable),
             updated_at = now()
           WHERE org_id = $1 AND id = $2 AND ticket_id IS NOT NULL"#,
        org_id,
        id,
        description,
        quantity,
        unit_cost_minor,
        billable
    )
    .execute(&mut *executor)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn remove_cost_line(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<bool> {
    let billed = sqlx::query_scalar!(
        r#"SELECT (invoice_line_id IS NOT NULL) AS billed FROM ticket_cost_lines
           WHERE org_id = $1 AND id = $2 AND ticket_id IS NOT NULL"#,
        org_id,
        id
    )
    .fetch_optional(&mut *executor)
    .await?
    .ok_or(DbError::NotFound)?;
    if billed.unwrap_or(false) {
        return Err(DbError::Conflict("cost line already billed".into()));
    }
    let res = sqlx::query!(
        "DELETE FROM ticket_cost_lines WHERE org_id = $1 AND id = $2 AND ticket_id IS NOT NULL",
        org_id,
        id
    )
    .execute(&mut *executor)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_expenses<'e, E>(
    executor: E,
    org_id: Uuid,
    ticket_id: Uuid,
) -> DbResult<Vec<TicketExpense>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "SELECT {EXPENSE_COLS} FROM ticket_expenses \
         WHERE org_id = $1 AND ticket_id = $2 ORDER BY incurred_at"
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(ticket_id)
        .fetch_all(executor)
        .await?;
    rows.into_iter().map(expense_from).collect()
}

/// Wave 32 lane 7: reconciliation reads linked expenses by id in one
/// round trip (draft.expense_id → the reimbursement amount).
pub async fn list_expenses_by_ids<'e, E>(
    executor: E,
    org_id: Uuid,
    ids: &[Uuid],
) -> DbResult<Vec<TicketExpense>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {EXPENSE_COLS} FROM ticket_expenses \
         WHERE org_id = $1 AND id = ANY($2) ORDER BY incurred_at"
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(ids)
        .fetch_all(executor)
        .await?;
    rows.into_iter().map(expense_from).collect()
}

pub async fn insert_expense<'e, E>(executor: E, e: &TicketExpense) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO ticket_expenses
             (id, org_id, ticket_id, description, amount_minor, currency,
              billable, fx_rate_used, fx_rate_date, fx_source, base_amount_minor,
              incurred_by, incurred_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::numeric, $9, $10, $11, $12, $13)"#,
        e.id,
        e.org_id,
        e.ticket_id,
        e.description,
        e.amount_minor,
        e.currency,
        e.billable,
        e.fx_rate_used,
        e.fx_rate_date,
        e.fx_source,
        e.base_amount_minor,
        e.incurred_by,
        e.incurred_at
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn update_expense(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
    description: Option<&str>,
    amount_minor: Option<i64>,
    billable: Option<bool>,
) -> DbResult<()> {
    let billed = sqlx::query_scalar!(
        r#"SELECT (invoice_line_id IS NOT NULL) AS billed FROM ticket_expenses
           WHERE org_id = $1 AND id = $2"#,
        org_id,
        id
    )
    .fetch_optional(&mut *executor)
    .await?
    .ok_or(DbError::NotFound)?;
    if billed.unwrap_or(false) {
        return Err(DbError::Conflict("expense already billed".into()));
    }
    let res = sqlx::query!(
        r#"UPDATE ticket_expenses SET
             description = COALESCE($3, description),
             amount_minor = COALESCE($4, amount_minor),
             billable = COALESCE($5, billable),
             updated_at = now()
           WHERE org_id = $1 AND id = $2"#,
        org_id,
        id,
        description,
        amount_minor,
        billable
    )
    .execute(&mut *executor)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn remove_expense(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<bool> {
    let billed = sqlx::query_scalar!(
        r#"SELECT (invoice_line_id IS NOT NULL) AS billed FROM ticket_expenses
           WHERE org_id = $1 AND id = $2"#,
        org_id,
        id
    )
    .fetch_optional(&mut *executor)
    .await?
    .ok_or(DbError::NotFound)?;
    if billed.unwrap_or(false) {
        return Err(DbError::Conflict("expense already billed".into()));
    }
    let res = sqlx::query!(
        "DELETE FROM ticket_expenses WHERE org_id = $1 AND id = $2",
        org_id,
        id
    )
    .execute(&mut *executor)
    .await?;
    Ok(res.rows_affected() > 0)
}

// --- invoicing candidate feed ---------------------------------------------------------

/// One billable-unbilled candidate line for an invoice run's T&M-style
/// sweep. `source` distinguishes the construct that produced it.
#[derive(Debug, Clone)]
pub struct InvoiceCandidateLine {
    pub ticket_id: Uuid,
    /// The ticket's human number and title, so a ledger can name the ticket a
    /// candidate belongs to instead of printing an id prefix. A person reads
    /// `#18402`; they do not read `6d657269…`.
    pub ticket_number: String,
    pub ticket_title: String,
    pub client_id: Option<Uuid>,
    pub source: &'static str,
    pub line_id: Uuid,
    pub description: String,
    pub amount_minor: i64,
    pub currency: String,
}

/// One billable direct-project cost line, kept separate from the v1 ticket
/// candidate contract. The v1 feed's non-null ticket identity stays intact.
pub struct ProjectInvoiceCandidateLine {
    pub project_id: Uuid,
    pub project_name: String,
    pub client_id: Option<Uuid>,
    pub line_id: Uuid,
    pub description: String,
    pub amount_minor: i64,
    pub currency: String,
}

/// Every billable, not-yet-billed ticket cost line + expense in the org the
/// caller may see, oldest first — the v1 invoicing candidate feed. Direct
/// project draws are exposed through [`list_project_invoice_candidates`] so a
/// v1 consumer always receives a ticket candidate.
pub async fn list_invoice_candidates(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    scope: crate::purchasing::ClientScope,
) -> DbResult<Vec<InvoiceCandidateLine>> {
    let cost_rows = sqlx::query!(
        r#"SELECT t.id AS ticket_id, t.number AS ticket_number, t.title AS ticket_title,
                  t.client_id, c.id AS line_id, c.description,
                  round(c.quantity * c.unit_cost_minor)::bigint AS "amount_minor!", c.currency
           FROM ticket_cost_lines c
           JOIN tickets t ON t.org_id = c.org_id AND t.id = c.ticket_id
           WHERE c.org_id = $1 AND c.billable AND c.invoice_line_id IS NULL
             AND NOT EXISTS (
               SELECT 1 FROM credit_line_dispositions d
                WHERE d.org_id = c.org_id
                  AND d.source_kind = 'ticket_cost_line'
                  AND d.source_id = c.id)
             AND ($3::boolean
                  OR t.client_id IS NULL
                  OR NOT EXISTS (
                    SELECT 1 FROM clients cl
                     WHERE cl.org_id = c.org_id
                       AND cl.id = t.client_id
                       AND cl.restricted_to <> '[]'::jsonb
                       AND NOT (cl.restricted_to ? $2)))"#,
        org_id,
        scope.viewer_id.to_string(),
        scope.sees_every_client,
    )
    .fetch_all(&mut *executor)
    .await?;
    let expense_rows = sqlx::query!(
        r#"SELECT t.id AS ticket_id, t.number AS ticket_number, t.title AS ticket_title,
                  t.client_id, e.id AS line_id, e.description,
                  e.amount_minor, e.currency
           FROM ticket_expenses e JOIN tickets t ON t.org_id = e.org_id AND t.id = e.ticket_id
           WHERE e.org_id = $1 AND e.billable AND e.invoice_line_id IS NULL
             AND ($3::boolean
                  OR t.client_id IS NULL
                  OR NOT EXISTS (
                    SELECT 1 FROM clients cl
                     WHERE cl.org_id = t.org_id
                       AND cl.id = t.client_id
                       AND cl.restricted_to <> '[]'::jsonb
                       AND NOT (cl.restricted_to ? $2)))"#,
        org_id,
        scope.viewer_id.to_string(),
        scope.sees_every_client,
    )
    .fetch_all(&mut *executor)
    .await?;
    let mut out: Vec<InvoiceCandidateLine> = cost_rows
        .into_iter()
        .map(|r| InvoiceCandidateLine {
            ticket_id: r.ticket_id,
            ticket_number: r.ticket_number,
            ticket_title: r.ticket_title,
            client_id: r.client_id,
            source: "cost",
            line_id: r.line_id,
            description: r.description,
            amount_minor: r.amount_minor,
            currency: r.currency,
        })
        .collect();
    out.extend(expense_rows.into_iter().map(|r| InvoiceCandidateLine {
        ticket_id: r.ticket_id,
        ticket_number: r.ticket_number,
        ticket_title: r.ticket_title,
        client_id: r.client_id,
        source: "expense",
        line_id: r.line_id,
        description: r.description,
        amount_minor: r.amount_minor,
        currency: r.currency,
    }));
    Ok(out)
}

/// Every billable, not-yet-billed direct project cost line the caller may
/// see, oldest first. A separate feed preserves the v1 ticket-candidate shape.
pub async fn list_project_invoice_candidates(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    scope: crate::purchasing::ClientScope,
) -> DbResult<Vec<ProjectInvoiceCandidateLine>> {
    let rows = sqlx::query!(
        r#"SELECT p.id AS project_id, p.name AS project_name, p.client_id,
                  c.id AS line_id, c.description,
                  round(c.quantity * c.unit_cost_minor)::bigint AS "amount_minor!", c.currency
           FROM ticket_cost_lines c
           JOIN projects p ON p.org_id = c.org_id AND p.id = c.project_id
           WHERE c.org_id = $1 AND c.billable AND c.invoice_line_id IS NULL
             AND c.project_id IS NOT NULL
             AND NOT EXISTS (
               SELECT 1 FROM credit_line_dispositions d
                WHERE d.org_id = c.org_id
                  AND d.source_kind = 'ticket_cost_line'
                  AND d.source_id = c.id)
             AND ($3::boolean
                  OR p.client_id IS NULL
                  OR NOT EXISTS (
                    SELECT 1 FROM clients cl
                     WHERE cl.org_id = c.org_id
                       AND cl.id = p.client_id
                       AND cl.restricted_to <> '[]'::jsonb
                       AND NOT (cl.restricted_to ? $2)))"#,
        org_id,
        scope.viewer_id.to_string(),
        scope.sees_every_client,
    )
    .fetch_all(&mut *executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| ProjectInvoiceCandidateLine {
            project_id: r.project_id,
            project_name: r.project_name,
            client_id: r.client_id,
            line_id: r.line_id,
            description: r.description,
            amount_minor: r.amount_minor,
            currency: r.currency,
        })
        .collect())
}

/// Marks the named candidate lines consumed by one invoice line id
/// (cost lines + expenses share the marker shape). Only unbilled rows
/// update — re-runs are inert, not double-marked.
pub async fn mark_candidates_billed(
    executor: &mut sqlx::PgConnection,
    org_id: Uuid,
    cost_line_ids: &[Uuid],
    expense_ids: &[Uuid],
    invoice_line_id: Uuid,
) -> DbResult<()> {
    if !cost_line_ids.is_empty() {
        sqlx::query!(
            r#"UPDATE ticket_cost_lines SET invoice_line_id = $3, updated_at = now()
               WHERE org_id = $1 AND invoice_line_id IS NULL AND id = ANY($2)"#,
            org_id,
            cost_line_ids,
            invoice_line_id
        )
        .execute(&mut *executor)
        .await?;
    }
    if !expense_ids.is_empty() {
        sqlx::query!(
            r#"UPDATE ticket_expenses SET invoice_line_id = $3, updated_at = now()
               WHERE org_id = $1 AND invoice_line_id IS NULL AND id = ANY($2)"#,
            org_id,
            expense_ids,
            invoice_line_id
        )
        .execute(&mut *executor)
        .await?;
    }
    Ok(())
}

/// Inserts a cost line that names the row which produced it. The plain
/// [`insert_cost_line`] carries no source; a stock consumption needs one, so
/// the ledger row and the job's cost can cite each other.
pub async fn insert_sourced_cost_line(
    conn: &mut sqlx::PgConnection,
    line: &core_domain::entities::TicketCostLine,
    source_kind: &str,
    source_id: Uuid,
    reporting_class: Option<&str>,
) -> DbResult<()> {
    line.validate_parent()
        .map_err(|e| DbError::Conflict(e.to_string()))?;
    sqlx::query!(
        r#"INSERT INTO ticket_cost_lines
             (id, org_id, ticket_id, project_id, kind, description, quantity, unit_cost_minor,
              currency, billable, fx_rate_used, fx_rate_date, fx_source,
              base_amount_minor, invoice_line_id, created_by, created_at, updated_at,
              reporting_class, source_kind, source_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7::double precision, $8, $9, $10, $11::text::numeric, $12, $13,
                   $14, $15, $16, $17, $18, $19, $20, $21)"#,
        line.id,
        line.org_id,
        line.ticket_id,
        line.project_id,
        line.kind.as_str(),
        line.description,
        line.quantity,
        line.unit_cost_minor,
        line.currency,
        line.billable,
        line.fx_rate_used,
        line.fx_rate_date,
        line.fx_source,
        line.base_amount_minor,
        line.invoice_line_id,
        line.created_by,
        line.created_at,
        line.updated_at,
        reporting_class,
        source_kind,
        source_id,
    )
    .execute(conn)
    .await?;
    Ok(())
}
