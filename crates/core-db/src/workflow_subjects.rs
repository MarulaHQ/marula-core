//! Resolving a workflow subject record inside an org-scoped transaction.
//!
//! The domain owns the subject vocabulary (`core_domain::workflow_subjects`);
//! this module is the only place that turns a `(kind, id)` into the facts a
//! run needs: whether the record exists, its client scope, and the minimal
//! snapshot `subject.<path>` reads. Lookup is always org-scoped (plus RLS).
//!
//! Non-purpose: no permission decision (the caller checks the descriptor's
//! matrix + ClientScope), no writes.

use crate::{DbError, DbResult};
use core_domain::automations::AutomationSubjectKind;
use core_domain::workflow_subjects::descriptor;
use serde_json::{json, Value};
use sqlx::PgConnection;
use uuid::Uuid;

/// A resolved subject record's minimal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSubject {
    pub kind: AutomationSubjectKind,
    pub id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    /// The subject's natural owner/assignee for `human.task` assignment
    /// (a ticket's assignee), when the record has one.
    pub owner_user_id: Option<Uuid>,
    pub label: String,
    /// Snapshot exposed as `subject.<path>` in the run context.
    pub snapshot: Value,
}

/// Org-scoped lookup. A missing id is `DbError::NotFound` (indistinguishable
/// from another org's row under RLS).
pub async fn resolve_subject(
    conn: &mut PgConnection,
    org_id: Uuid,
    kind: AutomationSubjectKind,
    id: Option<Uuid>,
) -> DbResult<ResolvedSubject> {
    let d = descriptor(kind);
    if !d.requires_id {
        return Ok(ResolvedSubject {
            kind,
            id: None,
            client_id: None,
            owner_user_id: None,
            label: d.label.to_string(),
            snapshot: json!({ "organization_id": org_id }),
        });
    }
    let id = id.ok_or(DbError::NotFound)?;
    match kind {
        AutomationSubjectKind::Ticket => {
            let row = sqlx::query!(
                r#"SELECT title, number, board_id, client_id, assignee_id
                   FROM tickets WHERE org_id = $1 AND id = $2"#,
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let title = row.title;
            let number = row.number;
            let board_id = row.board_id;
            let client_id = row.client_id;
            let assignee_id = row.assignee_id;
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id,
                owner_user_id: assignee_id,
                label: format!("{number} {title}"),
                snapshot: json!({
                    "id": id, "ticket_id": id, "title": title, "number": number,
                    "board_id": board_id, "client_id": client_id, "assignee_id": assignee_id,
                }),
            })
        }
        AutomationSubjectKind::Board => {
            let row = sqlx::query!(
                "SELECT name FROM boards WHERE org_id = $1 AND id = $2",
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let name = row.name;
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id: None,
                owner_user_id: None,
                label: name.clone(),
                snapshot: json!({ "id": id, "board_id": id, "name": name }),
            })
        }
        AutomationSubjectKind::Client => {
            let row = sqlx::query!(
                "SELECT name, restricted_to FROM clients WHERE org_id = $1 AND id = $2",
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let name = row.name;
            let restricted = row.restricted_to;
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id: Some(id),
                owner_user_id: None,
                label: name.clone(),
                snapshot: json!({
                    "id": id, "client_id": id, "name": name,
                    "restricted_to": restricted,
                }),
            })
        }
        AutomationSubjectKind::Asset => {
            let row = sqlx::query!(
                "SELECT name, tag, client_id FROM device_assets WHERE org_id = $1 AND id = $2",
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let name = row.name;
            let tag = row.tag;
            let client_id = row.client_id;
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id,
                owner_user_id: None,
                label: format!("{tag} {name}"),
                snapshot: json!({
                    "id": id, "asset_id": id, "device_asset_id": id, "name": name,
                    "tag": tag, "client_id": client_id,
                }),
            })
        }
        AutomationSubjectKind::User => {
            let row = sqlx::query!(
                "SELECT display_name, email, is_active FROM users WHERE org_id = $1 AND id = $2",
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let display_name = row.display_name;
            let email = row.email;
            let is_active = row.is_active;
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id: None,
                owner_user_id: Some(id),
                label: display_name.clone(),
                snapshot: json!({
                    "id": id, "user_id": id, "display_name": display_name,
                    "email": email, "is_active": is_active,
                }),
            })
        }
        AutomationSubjectKind::Invoice => {
            let row = sqlx::query!(
                r#"SELECT number, status, client_id, contract_id
                   FROM invoices WHERE org_id = $1 AND id = $2"#,
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let number = row.number;
            let status = row.status;
            let client_id = Some(row.client_id);
            let contract_id = row.contract_id;
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id,
                owner_user_id: None,
                label: number.clone(),
                snapshot: json!({
                    "id": id, "invoice_id": id, "number": number, "status": status,
                    "client_id": client_id, "contract_id": contract_id,
                }),
            })
        }
        AutomationSubjectKind::Contract => {
            let row = sqlx::query!(
                r#"SELECT name, number, status, client_id
                   FROM contracts WHERE org_id = $1 AND id = $2"#,
                org_id,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(DbError::NotFound)?;
            let name = row.name;
            let number = row.number;
            let status = row.status;
            let client_id = Some(row.client_id);
            Ok(ResolvedSubject {
                kind,
                id: Some(id),
                client_id,
                owner_user_id: None,
                label: format!("{number} {name}"),
                snapshot: json!({
                    "id": id, "contract_id": id, "name": name, "number": number,
                    "status": status, "client_id": client_id,
                }),
            })
        }
        AutomationSubjectKind::Organization => unreachable!("handled above"),
    }
}
