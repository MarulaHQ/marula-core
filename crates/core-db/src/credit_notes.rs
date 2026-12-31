//! Credit notes persistence (the private build tracker Money+docs backend gap; migration
//! 0058): the credit document, its application ledger, and the
//! allocation counters.
//!
//! Every read and write carries an explicit `org_id` predicate on top of
//! the migration's RLS policies (same posture as the rest of the crate).
//! Allocation counters move through compare-and-set UPDATEs
//! (`remaining >= amount`) so concurrent applies/refunds can never
//! over-allocate a credit — the `None` return is the typed
//! "not enough credit left" signal the API maps to a 409.

use crate::{DbError, DbResult};
use core_domain::entities::{CreditNote, CreditNoteApplication, CreditNoteLine, CreditNoteStatus};
use sqlx::{PgConnection, Postgres};
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
struct CreditNoteRow {
    id: Uuid,
    org_id: Uuid,
    number: String,
    client_id: Uuid,
    issued_against_invoice_id: Option<Uuid>,
    status: String,
    currency: String,
    total_minor: i64,
    applied_minor: i64,
    refunded_minor: i64,
    reason: Option<String>,
    fx_rate_used: Option<String>,
    fx_rate_date: Option<chrono::NaiveDate>,
    fx_source: Option<String>,
    base_total_minor: Option<i64>,
    created_by: Option<Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

fn credit_note_row(r: CreditNoteRow) -> CreditNote {
    CreditNote {
        id: r.id,
        org_id: r.org_id,
        number: r.number,
        client_id: r.client_id,
        issued_against_invoice_id: r.issued_against_invoice_id,
        status: CreditNoteStatus::from_str(&r.status).unwrap_or(CreditNoteStatus::Issued),
        currency: r.currency,
        total_minor: r.total_minor,
        applied_minor: r.applied_minor,
        refunded_minor: r.refunded_minor,
        reason: r.reason,
        fx_rate_used: r.fx_rate_used,
        fx_rate_date: r.fx_rate_date,
        fx_source: r.fx_source,
        base_total_minor: r.base_total_minor,
        created_by: r.created_by,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }
}

const COLUMNS: &str = "id, org_id, number, client_id, issued_against_invoice_id, status, currency,
                        total_minor, applied_minor, refunded_minor, reason,
                        fx_rate_used::text AS fx_rate_used, fx_rate_date, fx_source,
                        base_total_minor, created_by, created_at, updated_at";

/// Serializes credit-issue and credit-application work for one credit row.
pub async fn lock_credit_note(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<()> {
    let _: Option<Uuid> = sqlx::query_scalar!(
        r#"SELECT id FROM credit_notes WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
        org_id,
        id,
    )
    .fetch_optional(conn)
    .await?;
    Ok(())
}

/// Total face value of issued credits already raised against one invoice.
pub async fn issued_credit_total_for_invoice(
    conn: &mut PgConnection,
    org_id: Uuid,
    invoice_id: Uuid,
) -> DbResult<i64> {
    let total = sqlx::query_scalar!(
        r#"SELECT COALESCE(SUM(total_minor), 0)::bigint AS "total!"
           FROM credit_notes
           WHERE org_id = $1 AND issued_against_invoice_id = $2 AND status = 'issued'"#,
        org_id,
        invoice_id,
    )
    .fetch_one(conn)
    .await?;
    Ok(total)
}

/// Total locked base already carried by issued credits against one invoice.
/// Legacy rows with no base snapshot count as zero.
pub async fn issued_credit_base_total_for_invoice(
    conn: &mut PgConnection,
    org_id: Uuid,
    invoice_id: Uuid,
) -> DbResult<i64> {
    let total = sqlx::query_scalar!(
        r#"SELECT COALESCE(SUM(COALESCE(base_total_minor, 0)), 0)::bigint AS "total!"
           FROM credit_notes
           WHERE org_id = $1 AND issued_against_invoice_id = $2 AND status = 'issued'"#,
        org_id,
        invoice_id,
    )
    .fetch_one(conn)
    .await?;
    Ok(total)
}

pub async fn insert_credit_note<'e, E>(executor: E, note: &CreditNote) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO credit_notes (id, org_id, number, client_id, issued_against_invoice_id,
                                     status, currency, total_minor, applied_minor,
                                     refunded_minor, reason, fx_rate_used, fx_rate_date,
                                     fx_source, base_total_minor, created_by)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, 0, $9,
                   $10::text::numeric, $11, $12, $13, $14)"#,
        note.id,
        note.org_id,
        note.number,
        note.client_id,
        note.issued_against_invoice_id,
        note.status.as_str(),
        note.currency,
        note.total_minor,
        note.reason,
        note.fx_rate_used,
        note.fx_rate_date,
        note.fx_source,
        note.base_total_minor,
        note.created_by,
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn get_credit_note<'e, E>(executor: E, org_id: Uuid, id: Uuid) -> DbResult<CreditNote>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!("SELECT {COLUMNS} FROM credit_notes WHERE org_id = $1 AND id = $2");
    let row = sqlx::query_as::<_, CreditNoteRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(executor)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(credit_note_row(row))
}

pub struct CreditNoteFilters {
    pub client_id: Option<Uuid>,
    /// Exact status: `issued` | `void`.
    pub status: Option<String>,
}

pub async fn list_credit_notes<'e, E>(
    executor: E,
    org_id: Uuid,
    filters: &CreditNoteFilters,
    limit: i64,
) -> DbResult<Vec<CreditNote>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "SELECT {COLUMNS} FROM credit_notes
         WHERE org_id = $1
           AND ($2::uuid IS NULL OR client_id = $2)
           AND ($3::text IS NULL OR status = $3)
         ORDER BY created_at DESC, id DESC
         LIMIT $4"
    );
    let rows = sqlx::query_as::<_, CreditNoteRow>(&sql)
        .bind(org_id)
        .bind(filters.client_id)
        .bind(filters.status.clone())
        .bind(limit)
        .fetch_all(executor)
        .await?;
    Ok(rows.into_iter().map(credit_note_row).collect())
}

/// Moves `amount` from remaining onto `applied_minor`. `None` means the
/// note is voided or does not have enough remaining credit.
pub async fn apply_credit<'e, E>(
    executor: E,
    org_id: Uuid,
    id: Uuid,
    amount_minor: i64,
) -> DbResult<Option<CreditNote>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "UPDATE credit_notes SET applied_minor = applied_minor + $3, updated_at = now()
         WHERE org_id = $1 AND id = $2 AND status = 'issued'
           AND total_minor - applied_minor - refunded_minor >= $3
         RETURNING {COLUMNS}"
    );
    let row = sqlx::query_as::<_, CreditNoteRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(amount_minor)
        .fetch_optional(executor)
        .await?;
    Ok(row.map(credit_note_row))
}

/// Moves `amount` from remaining onto `refunded_minor`. `None` means the
/// note is voided or does not have enough remaining credit.
pub async fn refund_credit<'e, E>(
    executor: E,
    org_id: Uuid,
    id: Uuid,
    amount_minor: i64,
) -> DbResult<Option<CreditNote>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "UPDATE credit_notes SET refunded_minor = refunded_minor + $3, updated_at = now()
         WHERE org_id = $1 AND id = $2 AND status = 'issued'
           AND total_minor - applied_minor - refunded_minor >= $3
         RETURNING {COLUMNS}"
    );
    let row = sqlx::query_as::<_, CreditNoteRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(amount_minor)
        .fetch_optional(executor)
        .await?;
    Ok(row.map(credit_note_row))
}

/// Voids a note that has no allocations. `None` means the note does not
/// exist, is already void, or has moved value (applied/refunded > 0).
pub async fn void_credit_note<'e, E>(
    executor: E,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<Option<CreditNote>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "UPDATE credit_notes SET status = 'void', updated_at = now()
         WHERE org_id = $1 AND id = $2 AND status = 'issued'
           AND applied_minor = 0 AND refunded_minor = 0
         RETURNING {COLUMNS}"
    );
    let row = sqlx::query_as::<_, CreditNoteRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(executor)
        .await?;
    Ok(row.map(credit_note_row))
}

// --- application ledger --------------------------------------------------------

pub async fn insert_application<'e, E>(
    executor: E,
    application: &CreditNoteApplication,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO credit_note_applications (id, org_id, credit_note_id, invoice_id,
                                                 amount_minor, payment_id, created_by)
           VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        application.id,
        application.org_id,
        application.credit_note_id,
        application.invoice_id,
        application.amount_minor,
        application.payment_id,
        application.created_by,
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn list_applications<'e, E>(
    executor: E,
    org_id: Uuid,
    credit_note_id: Uuid,
) -> DbResult<Vec<CreditNoteApplication>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let rows = sqlx::query_as!(
        CreditNoteApplication,
        r#"SELECT id, org_id, credit_note_id, invoice_id, amount_minor, payment_id,
                  created_by, created_at
           FROM credit_note_applications
           WHERE org_id = $1 AND credit_note_id = $2
           ORDER BY created_at DESC, id DESC"#,
        org_id,
        credit_note_id,
    )
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Appends the lines a credit corrects. Append-only: a wrong line is a second
/// credit, never an edit, which the migration's trigger enforces.
pub async fn insert_lines(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    credit_note_id: Uuid,
    lines: &[CreditNoteLine],
) -> DbResult<()> {
    for line in lines {
        sqlx::query!(
            r#"INSERT INTO credit_note_lines
                 (id, org_id, credit_note_id, source_kind, source_id, invoice_line_id,
                  description, quantity_minutes, amount_minor, base_amount_minor,
                  fx_rate_used, fx_rate_date, fx_source,
                  physical, disposition, position)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                       $11::text::numeric, $12, $13, $14, $15, $16)"#,
            line.id,
            org_id,
            credit_note_id,
            line.source_kind,
            line.source_id,
            line.invoice_line_id,
            line.description,
            line.quantity_minutes,
            line.amount_minor,
            line.base_amount_minor,
            line.fx_rate_used,
            line.fx_rate_date,
            line.fx_source,
            line.physical,
            line.disposition.as_deref(),
            line.position,
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// The lines a credit carries, in their written order.
pub async fn list_lines<'e, E>(
    executor: E,
    org_id: Uuid,
    credit_note_id: Uuid,
) -> DbResult<Vec<CreditNoteLine>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let rows = sqlx::query_as!(
        CreditNoteLine,
        r#"SELECT id, org_id, credit_note_id, source_kind, source_id, invoice_line_id,
                  description, quantity_minutes, amount_minor, base_amount_minor,
                  fx_rate_used::text AS fx_rate_used, fx_rate_date, fx_source,
                  physical, disposition, position, created_at
           FROM credit_note_lines
           WHERE org_id = $1 AND credit_note_id = $2
           ORDER BY position, id"#,
        org_id,
        credit_note_id,
    )
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Whether the row a credit line names exists in this organisation AND
/// belongs to the client the credit is raised for. The source vocabulary is
/// polymorphic, so each kind names its own table; a ticket cost line belongs
/// to its ticket's client, a direct project cost line to its project's
/// client, and a contract line or rental charge to its contract's.
pub async fn source_for_client_in_org(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    source_kind: &str,
    source_id: Uuid,
) -> DbResult<bool> {
    let found: Option<bool> = match source_kind {
        "ticket_cost_line" => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS(
                 SELECT 1 FROM ticket_cost_lines c
                   LEFT JOIN tickets t ON t.org_id = c.org_id AND t.id = c.ticket_id
                   LEFT JOIN projects p ON p.org_id = c.org_id AND p.id = c.project_id
                  WHERE c.org_id = $1 AND c.id = $2
                    AND COALESCE(t.client_id, p.client_id) = $3)"#,
                org_id,
                source_id,
                client_id,
            )
            .fetch_one(&mut *conn)
            .await?
        }
        "ticket_expense" => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS(
                 SELECT 1 FROM ticket_expenses e
                   JOIN tickets t ON t.org_id = e.org_id AND t.id = e.ticket_id
                  WHERE e.org_id = $1 AND e.id = $2 AND t.client_id = $3)"#,
                org_id,
                source_id,
                client_id,
            )
            .fetch_one(&mut *conn)
            .await?
        }
        "rental_charge" => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS(
                 SELECT 1 FROM rental_charges
                  WHERE org_id = $1 AND id = $2 AND client_id = $3)"#,
                org_id,
                source_id,
                client_id,
            )
            .fetch_one(&mut *conn)
            .await?
        }
        "contract_line" => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS(
                 SELECT 1 FROM contracts
                  WHERE org_id = $1 AND id = $2 AND client_id = $3)"#,
                org_id,
                source_id,
                client_id,
            )
            .fetch_one(&mut *conn)
            .await?
        }
        other => {
            return Err(DbError::Conflict(format!(
                "unknown credit line source kind: {other}"
            )))
        }
    };
    Ok(found.unwrap_or(false))
}

/// What a corrected invoice line is: the invoice it sits on, the client that
/// invoice belongs to, and the source it already names. A credit that names a
/// line must agree with all three, or it would put one charge on another
/// document and claim a source the line does not carry.
pub struct InvoiceLineBinding {
    pub invoice_id: Uuid,
    pub client_id: Uuid,
    pub source_kind: String,
    pub source_id: Uuid,
}

pub async fn invoice_line_binding(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    invoice_line_id: Uuid,
) -> DbResult<Option<InvoiceLineBinding>> {
    let row = sqlx::query!(
        r#"SELECT il.invoice_id, i.client_id,
                  il.source_kind, il.source_id
             FROM invoice_lines il
             JOIN invoices i ON i.org_id = il.org_id AND i.id = il.invoice_id
            WHERE il.org_id = $1 AND il.id = $2"#,
        org_id,
        invoice_line_id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|r| InvoiceLineBinding {
        invoice_id: r.invoice_id,
        client_id: r.client_id,
        source_kind: r.source_kind.unwrap_or_else(|| "contract_line".to_string()),
        source_id: r.source_id.unwrap_or_default(),
    }))
}

// --- physical credit dispositions (issue #508) ------------------------------

/// The stock consumption behind a credited cost line. `stock_movement_id` is
/// None for a manual/free-form cost line that never came from stock.
#[derive(Debug, Clone, Copy)]
pub struct PhysicalCreditSource {
    pub cost_line_id: Uuid,
    pub invoice_line_id: Option<Uuid>,
    pub ticket_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub stock_movement_id: Option<Uuid>,
}

/// Reads the cost line and its linked stock movement (when one exists), so the
/// route can attach the corrected invoice line before the credit line is
/// inserted, check the ticket/project access the stock reversal would apply,
/// and refuse a physical credit with no stock source. The movement is locked
/// before the cost line (the same order reversal and the physical writer use),
/// then the cost line is read under its own lock so a concurrent invoice claim
/// cannot slip between the binding read and the credit-line insert.
pub async fn physical_source(
    conn: &mut PgConnection,
    org_id: Uuid,
    source_id: Uuid,
) -> DbResult<Option<PhysicalCreditSource>> {
    struct MovementLinkRow {
        stock_movement_id: Option<Uuid>,
    }
    let link = sqlx::query_as!(
        MovementLinkRow,
        r#"SELECT m.id AS stock_movement_id
             FROM ticket_cost_lines c
             LEFT JOIN stock_movements m
               ON m.org_id = c.org_id
              AND ((c.source_kind = 'stock_movement' AND m.id = c.source_id)
                OR m.ticket_cost_line_id = c.id)
            WHERE c.org_id = $1 AND c.id = $2"#,
        org_id,
        source_id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    let Some(link) = link else {
        return Ok(None);
    };
    // Serialize two credits of the same charge against each other and against
    // a reversal: every writer locks the consumption row before reading or
    // writing its disposition state. Holding it here means the caller's
    // `cost_line_credited` check sees a rival that committed while we waited.
    if let Some(movement_id) = link.stock_movement_id {
        let locked = sqlx::query_scalar!(
            r#"SELECT kind FROM stock_movements
                WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
            org_id,
            movement_id,
        )
        .fetch_optional(&mut *conn)
        .await?;
        if locked.is_none() {
            return Ok(None);
        }
    }
    struct SourceRow {
        cost_line_id: Uuid,
        invoice_line_id: Option<Uuid>,
        ticket_id: Option<Uuid>,
        project_id: Option<Uuid>,
    }
    let row = sqlx::query_as!(
        SourceRow,
        r#"SELECT id AS "cost_line_id!", invoice_line_id, ticket_id, project_id
             FROM ticket_cost_lines
            WHERE org_id = $1 AND id = $2
            FOR UPDATE"#,
        org_id,
        source_id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(PhysicalCreditSource {
        cost_line_id: row.cost_line_id,
        invoice_line_id: row.invoice_line_id,
        ticket_id: row.ticket_id,
        project_id: row.project_id,
        stock_movement_id: link.stock_movement_id,
    }))
}

/// Whether a credit note committed any physical credit disposition.
pub async fn has_physical_disposition(
    conn: &mut PgConnection,
    org_id: Uuid,
    credit_note_id: Uuid,
) -> DbResult<bool> {
    let found = sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM credit_line_dispositions
              WHERE org_id = $1 AND credit_note_id = $2)"#,
        org_id,
        credit_note_id,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(found.unwrap_or(false))
}

/// Whether a cost line already has a physical credit disposition. The route
/// checks this before writing so a repeat is the typed `unit_already_credited`
/// conflict; the unique index is the racing backstop.
pub async fn cost_line_credited(
    conn: &mut PgConnection,
    org_id: Uuid,
    cost_line_id: Uuid,
) -> DbResult<bool> {
    let credited = sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM credit_line_dispositions
              WHERE org_id = $1 AND source_kind = 'ticket_cost_line' AND source_id = $2)"#,
        org_id,
        cost_line_id,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(credited.unwrap_or(false))
}

/// Whether a stock consumption already has a physical credit disposition.
/// Checking the consumption itself keeps reversal protection when a deleted
/// cost line clears `stock_movements.ticket_cost_line_id`.
pub async fn use_credited(
    conn: &mut PgConnection,
    org_id: Uuid,
    movement_id: Uuid,
) -> DbResult<bool> {
    let credited = sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM credit_line_dispositions
              WHERE org_id = $1 AND consumed_movement_id = $2)"#,
        org_id,
        movement_id,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(credited.unwrap_or(false))
}

/// Everything a physical credit disposition needs to write its consequence.
pub struct PhysicalCreditDisposition {
    pub credit_note_id: Uuid,
    pub credit_note_line_id: Uuid,
    pub credit_note_number: String,
    pub client_id: Uuid,
    /// The credited cost line.
    pub source_id: Uuid,
    /// The stock consumption behind the credited cost line.
    pub stock_movement_id: Uuid,
    /// One of sale_stock, pool, refurbishment, parts, ewaste.
    pub disposition: String,
    /// The chosen restock location for sale_stock.
    pub location_id: Option<Uuid>,
    pub condition_grade: Option<String>,
    pub data_wipe_ref: Option<String>,
    /// E-waste line weight override; otherwise the item's canonical weight is used.
    pub weight_ng: Option<i128>,
    /// Whether an e-waste credit's returned unit stores data.
    pub data_bearing: bool,
    /// Whether the client requires data destruction before disposal.
    pub data_destruction_required: bool,
    pub user_id: Uuid,
    pub user_display_name: String,
}

/// What a physical credit disposition created, with every citation recorded.
#[derive(Debug, Clone)]
pub struct PhysicalCreditOutcome {
    pub id: Uuid,
    pub disposition: String,
    pub unit_state: String,
    pub stock_movement_id: Option<Uuid>,
    pub class_movement_id: Option<Uuid>,
    pub ewaste_intake_id: Option<Uuid>,
    pub ewaste_line_id: Option<Uuid>,
    /// The restock movement a `sale_stock` disposition wrote, so the caller can
    /// emit its stream event after the transaction writes the disposition.
    pub stock_movement: Option<core_domain::entities::StockMovement>,
}

fn truncate_chars(text: String, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Records the physical consequence of one credit line exactly once. The
/// caller runs this in the credit-note transaction after the credit line is
/// inserted; any refusal rolls the credit note back with it.
pub async fn apply_physical_disposition(
    conn: &mut PgConnection,
    org_id: Uuid,
    input: &PhysicalCreditDisposition,
) -> DbResult<PhysicalCreditOutcome> {
    struct SourceMovementRow {
        id: Uuid,
        stock_item_id: Uuid,
        kind: String,
        from_location_id: Option<Uuid>,
        qty_milli: i64,
        cost_minor: Option<i64>,
        currency: Option<String>,
        serial_id: Option<Uuid>,
        ticket_id: Option<Uuid>,
        project_id: Option<Uuid>,
    }
    let movement = sqlx::query_as!(
        SourceMovementRow,
        r#"SELECT id, stock_item_id, kind, from_location_id, qty_milli, cost_minor,
                  currency, serial_id, ticket_id, project_id
             FROM stock_movements
            WHERE org_id = $1 AND id = $2
            FOR UPDATE"#,
        org_id,
        input.stock_movement_id,
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| {
        DbError::Conflict(
            "a physical credit must correct a stock consumption; its cost line has no stock movement"
                .into(),
        )
    })?;
    if movement.kind != "consume" {
        return Err(DbError::Conflict(
            "a physical credit must correct a stock consumption, not another movement".into(),
        ));
    }
    let already_reversed = sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM stock_movements
              WHERE org_id = $1 AND reverses_movement_id = $2)"#,
        org_id,
        movement.id,
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(false);
    if already_reversed {
        return Err(DbError::Conflict(
            "that stock use was already reversed, so there is no unit left to dispose of".into(),
        ));
    }
    let already_credited = sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM credit_line_dispositions
              WHERE org_id = $1
                AND ((source_kind = 'ticket_cost_line' AND source_id = $2)
                  OR consumed_movement_id = $3))"#,
        org_id,
        input.source_id,
        movement.id,
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(false);
    if already_credited {
        return Err(DbError::Conflict(
            "this unit has already been credited and disposed of".into(),
        ));
    }

    // A pre-invoice physical return retires the corrected charge from the
    // invoicing feed in the same transaction. An already-invoiced line keeps
    // its invoice line citation instead.
    let invoice_line_id: Option<Option<Uuid>> = sqlx::query_scalar!(
        r#"SELECT invoice_line_id FROM ticket_cost_lines
            WHERE org_id = $1 AND id = $2
            FOR UPDATE"#,
        org_id,
        input.source_id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    match invoice_line_id {
        Some(None) => {
            sqlx::query!(
                r#"UPDATE ticket_cost_lines SET billable = false, updated_at = now()
                    WHERE org_id = $1 AND id = $2 AND invoice_line_id IS NULL"#,
                org_id,
                input.source_id,
            )
            .execute(&mut *conn)
            .await?;
        }
        Some(Some(_)) => {}
        None => {
            return Err(DbError::Conflict(
                "the credited cost line no longer exists".into(),
            ))
        }
    }

    let item = crate::stock::get_stock_item(&mut *conn, org_id, movement.stock_item_id).await?;

    struct SerialStateRow {
        custody_class: String,
        device_asset_id: Option<Uuid>,
        status: String,
        movement_out_id: Option<Uuid>,
        stock_item_id: Uuid,
        location_id: Option<Uuid>,
    }

    let disposition = input.disposition.as_str();
    let mut stock_movement_id: Option<Uuid> = None;
    let mut stock_movement: Option<core_domain::entities::StockMovement> = None;
    let mut class_movement_id: Option<Uuid> = None;
    let mut ewaste_intake_id: Option<Uuid> = None;
    let mut ewaste_line_id: Option<Uuid> = None;
    let mut weight_ng: Option<i128> = None;
    let mut location_id = input.location_id;
    let serial_id = movement.serial_id;
    let mut device_asset_id: Option<Uuid> = None;
    let unit_state: &str;

    // The consumed unit must still be out because of this consumption, and it
    // must be sale stock: a credit disposes of what a sale removed, not a unit
    // that has since been received or moved elsewhere.
    let serial = if let Some(sid) = serial_id {
        // Lock a paired unit in the established asset-then-serial order: a
        // concurrent loan or class movement may hold the asset while waiting
        // for the serial. Re-read the serial under its lock and refuse if the
        // pair changed while this transaction waited.
        let initial_asset: Option<Option<Uuid>> = sqlx::query_scalar!(
            r#"SELECT device_asset_id FROM stock_serials
                WHERE org_id = $1 AND id = $2"#,
            org_id,
            sid,
        )
        .fetch_optional(&mut *conn)
        .await?;
        let Some(initial_asset) = initial_asset else {
            return Err(DbError::Conflict(
                "the consumed unit no longer exists".into(),
            ));
        };
        if let Some(asset_id) = initial_asset {
            let _locked: Option<Uuid> = sqlx::query_scalar!(
                r#"SELECT id FROM device_assets
                    WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
                org_id,
                asset_id,
            )
            .fetch_optional(&mut *conn)
            .await?;
        }
        let row = sqlx::query_as!(
            SerialStateRow,
            r#"SELECT custody_class, device_asset_id, status, movement_out_id,
                      stock_item_id, location_id
                 FROM stock_serials
                WHERE org_id = $1 AND id = $2
                FOR UPDATE"#,
            org_id,
            sid,
        )
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| DbError::Conflict("the consumed unit no longer exists".into()))?;
        if row.device_asset_id != initial_asset {
            return Err(DbError::Conflict(
                "the unit was paired while the credit was recorded; retry".into(),
            ));
        }
        if row.status != "out" || row.movement_out_id != Some(movement.id) {
            return Err(DbError::Conflict(
                "the unit is no longer out because of this consumption; it moved since".into(),
            ));
        }
        if row.stock_item_id != movement.stock_item_id {
            return Err(DbError::Conflict(
                "the consumed serial belongs to another stock item".into(),
            ));
        }
        if row.custody_class != "sale_stock" {
            return Err(DbError::Conflict(format!(
                "only sale stock can be disposed by a credit; this unit is {}",
                row.custody_class
            )));
        }
        // The charge is being returned: release any ticket hold before the
        // class-movement trigger (or the e-waste intake trigger) checks it.
        sqlx::query!(
            r#"UPDATE stock_serials SET ticket_id = NULL, updated_at = now()
                WHERE org_id = $1 AND id = $2"#,
            org_id,
            sid,
        )
        .execute(&mut *conn)
        .await?;
        device_asset_id = row.device_asset_id;
        Some(row)
    } else {
        if item.kind == "serialized" {
            return Err(DbError::Conflict(
                "a serialized credit disposition needs the consumed serial".into(),
            ));
        }
        None
    };

    match disposition {
        "sale_stock" => {
            let target_location = location_id.ok_or_else(|| {
                DbError::Conflict("a sale-stock credit needs a restock location".into())
            })?;
            let location = crate::stock::get_stock_location(&mut *conn, org_id, target_location)
                .await
                .map_err(|e| match e {
                    DbError::NotFound => DbError::Conflict(
                        "the chosen restock location is not in this organisation".into(),
                    ),
                    other => other,
                })?;
            if !location.active {
                return Err(DbError::Conflict(
                    "the chosen restock location is archived".into(),
                ));
            }
            if !item.active {
                return Err(DbError::Conflict(
                    "the stock item is archived and cannot be restocked".into(),
                ));
            }
            if serial.as_ref().is_some_and(|row| row.location_id.is_some()) {
                return Err(DbError::Conflict(
                    "the consumed unit already has a shelf location".into(),
                ));
            }
            let restock = core_domain::entities::StockMovement {
                id: Uuid::now_v7(),
                org_id,
                stock_item_id: movement.stock_item_id,
                kind: "credit_restock".into(),
                from_location_id: None,
                to_location_id: Some(target_location),
                qty_milli: movement.qty_milli.abs(),
                cost_minor: movement.cost_minor,
                currency: movement.currency.clone(),
                fx_rate_used: None,
                fx_rate_date: None,
                fx_source: None,
                base_cost_minor: None,
                serial_id,
                client_id: None,
                ticket_id: movement.ticket_id,
                project_id: movement.project_id,
                carrier: None,
                tracking_ref: None,
                note: Some(truncate_chars(
                    format!(
                        "credit note {}: sale-stock restock",
                        input.credit_note_number
                    ),
                    500,
                )),
                created_by: Some(input.user_id),
                created_at: chrono::Utc::now(),
            };
            let restock_id = restock.id;
            let outcome = crate::stock::record_movement_linked(
                conn,
                &crate::stock::LedgerInput {
                    movement: restock,
                    item_name: item.name.clone(),
                    item_kind: item.kind.clone(),
                    serial_number: None,
                },
                crate::stock::MovementLinks {
                    credit_line_id: Some(input.credit_note_line_id),
                    ..Default::default()
                },
            )
            .await?;
            stock_movement_id = Some(outcome.movement.id);
            stock_movement = Some(outcome.movement);
            if let Some(sid) = serial_id {
                sqlx::query!(
                    r#"UPDATE stock_serials
                          SET status = 'in_stock', location_id = $3, ticket_id = NULL,
                              client_id = NULL, movement_in_id = $4, updated_at = now()
                        WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    sid,
                    target_location,
                    restock_id,
                )
                .execute(&mut *conn)
                .await?;
            }
            location_id = Some(target_location);
            unit_state = "restocked";
        }
        "pool" | "refurbishment" | "parts" => {
            let sid = serial_id.ok_or_else(|| {
                DbError::Conflict(format!(
                    "a {disposition} credit needs a serialized unit; this use was consumable stock"
                ))
            })?;
            let (to_class, grade, wipe, state_label, serial_after) = match disposition {
                "pool" => {
                    let grade = input
                        .condition_grade
                        .as_deref()
                        .map(str::trim)
                        .filter(|g| !g.is_empty());
                    if let Some(grade) = grade {
                        if !core_domain::entities::is_valid_return_condition(grade) {
                            return Err(DbError::Conflict(
                                "condition_grade must be one of: good, fair, damaged".into(),
                            ));
                        }
                    }
                    (
                        "rental_out",
                        grade,
                        input.data_wipe_ref.as_deref(),
                        "in_pool",
                        true,
                    )
                }
                "refurbishment" => (
                    "internal_fleet",
                    input.condition_grade.as_deref(),
                    None,
                    "in_repair",
                    false,
                ),
                _ => (
                    "internal_fleet",
                    input.condition_grade.as_deref(),
                    None,
                    "used_for_parts",
                    false,
                ),
            };
            let reason = truncate_chars(
                format!(
                    "credit note {}: {}{}",
                    input.credit_note_number,
                    match disposition {
                        "pool" => "commissioned into the rental pool",
                        "refurbishment" => "returned for refurbishment",
                        _ => "used for parts",
                    },
                    match grade {
                        Some(value) if disposition == "pool" => format!(" (condition {value})"),
                        _ => String::new(),
                    }
                ),
                500,
            );
            let class_move = crate::loans::record_credit_class_move(
                conn,
                org_id,
                input.user_id,
                crate::loans::PoolUnit {
                    side: crate::loans::UnitSide::Serial,
                    id: sid,
                },
                "sale_stock",
                to_class,
                &reason,
                input.credit_note_line_id,
                grade,
                wipe,
            )
            .await?;
            class_movement_id = Some(class_move.id);
            if let Some(asset_id) = device_asset_id {
                if state_label == "in_repair" || state_label == "used_for_parts" {
                    sqlx::query!(
                        r#"UPDATE device_assets SET status = $3, updated_at = now()
                            WHERE org_id = $1 AND id = $2"#,
                        org_id,
                        asset_id,
                        state_label,
                    )
                    .execute(&mut *conn)
                    .await?;
                }
            }
            // A paired refurbishment unit goes back on its origin shelf and is
            // held from issue by the asset's `in_repair` status (the release is
            // clearing that status). An unpaired serial has no asset status to
            // carry the hold, so it stays out of stock until received back after
            // repair; putting it back in stock would make it immediately
            // issuable.
            let held_by_asset = state_label == "in_repair" && device_asset_id.is_some();
            if serial_after || held_by_asset {
                sqlx::query!(
                    r#"UPDATE stock_serials
                          SET status = 'in_stock', location_id = $3, ticket_id = NULL,
                              client_id = NULL, updated_at = now()
                        WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    sid,
                    movement.from_location_id,
                )
                .execute(&mut *conn)
                .await?;
            } else {
                sqlx::query!(
                    r#"UPDATE stock_serials
                          SET status = 'out', location_id = NULL, ticket_id = NULL,
                              client_id = NULL, updated_at = now()
                        WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    sid,
                )
                .execute(&mut *conn)
                .await?;
            }
            unit_state = state_label;
        }
        "ewaste" => {
            let qty_milli = movement.qty_milli.abs();
            let quantity: i32 = if serial_id.is_some() {
                1
            } else {
                let units = (qty_milli + 999) / 1000;
                i32::try_from(units.max(1)).map_err(|_| {
                    DbError::Conflict(
                        "the consumable quantity is too large for one e-waste line".into(),
                    )
                })?
            };
            let resolved_weight = match input.weight_ng {
                Some(weight) => weight,
                None => {
                    let unit_weight = item.weight_ng.ok_or_else(|| {
                        DbError::Conflict(
                            "an e-waste credit needs a weight: set the stock item's weight or pass the credit line weight"
                                .into(),
                        )
                    })?;
                    // A consumable can be drawn in fractional units; scale the
                    // canonical per-unit weight by the exact quantity drawn
                    // (rounded up to the next nanogram) rather than by the
                    // whole-line count.
                    let scaled = if serial_id.is_some() {
                        i128::from(unit_weight)
                    } else {
                        (i128::from(unit_weight) * i128::from(qty_milli) + 999) / 1000
                    };
                    scaled.max(1)
                }
            };
            if resolved_weight <= 0 {
                return Err(DbError::Conflict(
                    "an e-waste credit line needs a positive weight".into(),
                ));
            }
            weight_ng = Some(resolved_weight);
            let intake_id = Uuid::now_v7();
            let received_by = if input.user_display_name.trim().is_empty() {
                format!("credit note {}", input.credit_note_number)
            } else {
                truncate_chars(input.user_display_name.trim().to_string(), 200)
            };
            let line = crate::ewaste::NewIntakeLine {
                line_kind: if serial_id.is_some() {
                    "serial".into()
                } else {
                    "lot".into()
                },
                serial_id,
                device_asset_id: None,
                lot_label: None,
                category: truncate_chars(item.name.clone(), 120),
                weight_ng: resolved_weight,
                quantity,
                data_bearing: input.data_bearing,
            };
            let intake = crate::ewaste::NewIntake {
                client_id: input.client_id,
                site_id: None,
                ticket_id: movement.ticket_id,
                reference: Some(input.credit_note_number.clone()),
                received_at: chrono::Utc::now(),
                received_by_name: received_by,
                received_by_user_id: Some(input.user_id),
                signature_document_id: None,
                document_reference: None,
                data_destruction_required: input.data_destruction_required,
                hazard_flags: Vec::new(),
                notes: Some(truncate_chars(
                    format!(
                        "Credit note {}: e-waste disposition",
                        input.credit_note_number
                    ),
                    4000,
                )),
                lines: vec![line],
                credit_note_line_id: Some(input.credit_note_line_id),
            };
            crate::ewaste::create_intake(conn, org_id, input.user_id, intake_id, &intake).await?;
            let lines = crate::ewaste::list_lines(conn, org_id, intake_id).await?;
            let line_id = lines
                .first()
                .ok_or_else(|| DbError::Corrupt("credit e-waste intake has no line".into()))?
                .id;
            ewaste_intake_id = Some(intake_id);
            ewaste_line_id = Some(line_id);
            if let Some(sid) = serial_id {
                let class_id = sqlx::query_scalar!(
                    r#"SELECT id FROM inventory_class_movements
                        WHERE org_id = $1 AND source_kind = 'credit_line' AND source_id = $2
                          AND unit_kind = 'serial' AND serial_id = $3
                        ORDER BY created_at DESC, id DESC
                        LIMIT 1"#,
                    org_id,
                    input.credit_note_line_id,
                    sid,
                )
                .fetch_optional(&mut *conn)
                .await?;
                class_movement_id = class_id;
                unit_state = "ewaste_custody";
            } else {
                unit_state = "lot";
            }
        }
        other => {
            return Err(DbError::Conflict(format!(
                "unknown physical credit disposition: {other}"
            )))
        }
    }

    let id = Uuid::now_v7();
    let weight_text = weight_ng.map(|value| value.to_string());
    sqlx::query!(
        r#"INSERT INTO credit_line_dispositions
             (id, org_id, credit_note_id, credit_note_line_id, source_kind, source_id,
              disposition, location_id, condition_grade, data_wipe_ref, unit_state,
              stock_item_id, serial_id, device_asset_id, stock_movement_id, class_movement_id,
              ewaste_intake_id, ewaste_line_id, weight_ng, created_by, consumed_movement_id)
           VALUES ($1, $2, $3, $4, 'ticket_cost_line', $5, $6, $7, $8, $9, $10,
                   $11, $12, $13, $14, $15, $16, $17, $18::text::numeric, $19, $20)"#,
        id,
        org_id,
        input.credit_note_id,
        input.credit_note_line_id,
        input.source_id,
        disposition,
        location_id,
        input.condition_grade.as_deref(),
        input.data_wipe_ref.as_deref(),
        unit_state,
        Some(movement.stock_item_id),
        serial_id,
        device_asset_id,
        stock_movement_id,
        class_movement_id,
        ewaste_intake_id,
        ewaste_line_id,
        weight_text.as_deref(),
        input.user_id,
        input.stock_movement_id,
    )
    .execute(&mut *conn)
    .await?;

    Ok(PhysicalCreditOutcome {
        id,
        disposition: disposition.to_string(),
        unit_state: unit_state.to_string(),
        stock_movement_id,
        class_movement_id,
        ewaste_intake_id,
        ewaste_line_id,
        stock_movement,
    })
}
