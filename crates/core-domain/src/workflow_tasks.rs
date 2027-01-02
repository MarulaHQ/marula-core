//! First-class human work for workflows (`human.task`).
//!
//! `flow.awaitApproval` is a yes/no approval gate over an agent proposal;
//! `human.task` is WORK: a named or role-assigned step carrying
//! instructions, a due date, structured fields, checklist/evidence rules,
//! completion, waiver and expiry. The two are deliberately distinct and the
//! registry documents the difference.
//!
//! This module is pure: it decodes the node's params into a typed
//! [`HumanTaskSpec`], validates completion/waiver payloads against the
//! declared form and evidence rules, and decides who is entitled to act.
//! Persistence, notifications and the run wake live in core-db/core-api and
//! the worker.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::automations::AutomationSubjectKind;
use crate::workflow_subjects::WorkflowSubjectKind;

/// The node type id for human work.
pub const HUMAN_TASK: &str = "human.task";

/// Where a task's assignee comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssigneeKind {
    /// One named staff user (`userId`).
    User,
    /// Any member holding a role (`role`, matched by role key or builtin name).
    Role,
    /// The subject's owner/assignee (ticket assignee, client account owner).
    SubjectOwner,
    /// Whoever started the run (manualstarter / workflow owner for events).
    Starter,
    /// Any eligible member of the organisation (least restrictive; use for queues).
    Any,
}

impl AssigneeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Role => "role",
            Self::SubjectOwner => "subject_owner",
            Self::Starter => "starter",
            Self::Any => "any",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "role" => Some(Self::Role),
            "subject_owner" => Some(Self::SubjectOwner),
            "starter" => Some(Self::Starter),
            "any" => Some(Self::Any),
            _ => None,
        }
    }
}

/// Structured form field kinds a `human.task` may declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormFieldKind {
    Text,
    LongText,
    Number,
    Date,
    Select,
    Checkbox,
    User,
    Record,
    Attachment,
}

impl FormFieldKind {
    pub const ALL: [FormFieldKind; 9] = [
        Self::Text,
        Self::LongText,
        Self::Number,
        Self::Date,
        Self::Select,
        Self::Checkbox,
        Self::User,
        Self::Record,
        Self::Attachment,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::LongText => "long_text",
            Self::Number => "number",
            Self::Date => "date",
            Self::Select => "select",
            Self::Checkbox => "checkbox",
            Self::User => "user",
            Self::Record => "record",
            Self::Attachment => "attachment",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "text" => Some(Self::Text),
            "long_text" => Some(Self::LongText),
            "number" => Some(Self::Number),
            "date" => Some(Self::Date),
            "select" => Some(Self::Select),
            "checkbox" => Some(Self::Checkbox),
            "user" => Some(Self::User),
            "record" => Some(Self::Record),
            "attachment" => Some(Self::Attachment),
            _ => None,
        }
    }
}

/// One structured field on a human task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormField {
    pub key: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(rename = "type")]
    pub kind: FormFieldKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// What evidence a completion must carry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRules {
    #[serde(default, rename = "requireNote")]
    pub require_note: bool,
    #[serde(default, rename = "minAttachments")]
    pub min_attachments: u32,
    #[serde(
        default,
        rename = "requiredFields",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub required_fields: Vec<String>,
}

/// The assignee rule decoded from node params.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssigneeRule {
    pub kind: AssigneeKind,
    pub user_id: Option<Uuid>,
    pub role: Option<String>,
}

/// A validated `human.task` node spec.
#[derive(Debug, Clone, PartialEq)]
pub struct HumanTaskSpec {
    pub title: String,
    pub instructions: Option<String>,
    pub assignee: AssigneeRule,
    /// Due offset from the task creation time, in seconds.
    pub due_in_secs: Option<i64>,
    /// Absolute due instant, when authored literally or resolved from a ref.
    pub due_at: Option<DateTime<Utc>>,
    /// Expiry offset from creation, in seconds.
    pub expires_in_secs: i64,
    pub expires_on: ExpiryAction,
    pub fields: Vec<FormField>,
    pub checklist: Vec<String>,
    pub evidence: EvidenceRules,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryAction {
    Fail,
    Continue,
    Route,
}

impl ExpiryAction {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("fail") => Self::Fail,
            Some("route") => Self::Route,
            _ => Self::Continue,
        }
    }
}

/// Why params did not decode into a spec.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TaskSpecError {
    #[error("human.task title is required")]
    MissingTitle,
    #[error("human.task assignee is invalid: {0}")]
    Assignee(String),
    #[error("human.task {0}")]
    Form(String),
    #[error("human.task {0}")]
    Duration(String),
}

fn parse_seconds(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(n) = raw.parse::<i64>() {
        return (n > 0).then_some(n);
    }
    let (digits, unit) = raw.split_at_checked(raw.len().saturating_sub(1))?;
    let n: i64 = digits.parse().ok()?;
    if n <= 0 {
        return None;
    }
    let secs = match unit {
        "s" => n.checked_mul(1)?,
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3_600)?,
        "d" => n.checked_mul(86_400)?,
        "w" => n.checked_mul(604_800)?,
        _ => return None,
    };
    (secs > 0).then_some(secs)
}

impl HumanTaskSpec {
    /// Decodes one node's (already `$ref`-resolved) params.
    pub fn from_params(params: &Value) -> Result<Self, TaskSpecError> {
        let title = params
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(TaskSpecError::MissingTitle)?
            .to_string();
        if title.chars().count() > 300 {
            return Err(TaskSpecError::Form("title is too long".into()));
        }
        let instructions = params
            .get("instructions")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let assignee_val = params
            .get("assignee")
            .ok_or_else(|| TaskSpecError::Assignee("assignee is required".into()))?;
        let kind_raw = assignee_val
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| TaskSpecError::Assignee("assignee.kind is required".into()))?;
        let kind = AssigneeKind::parse(kind_raw).ok_or_else(|| {
            TaskSpecError::Assignee(format!("unknown assignee kind {kind_raw:?}"))
        })?;
        let user_id = assignee_val
            .get("userId")
            .and_then(Value::as_str)
            .map(|s| {
                Uuid::parse_str(s)
                    .map_err(|_| TaskSpecError::Assignee("assignee.userId is not a UUID".into()))
            })
            .transpose()?;
        let role = assignee_val
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        match kind {
            AssigneeKind::User => {
                if user_id.is_none() || role.is_some() {
                    return Err(TaskSpecError::Assignee(
                        "an assignee of kind user needs userId and no role".into(),
                    ));
                }
            }
            AssigneeKind::Role => {
                if role.is_none() || user_id.is_some() {
                    return Err(TaskSpecError::Assignee(
                        "an assignee of kind role needs role and no userId".into(),
                    ));
                }
            }
            _ => {
                if user_id.is_some() || role.is_some() {
                    return Err(TaskSpecError::Assignee(format!(
                        "an assignee of kind {} carries no userId or role",
                        kind.as_str()
                    )));
                }
            }
        }

        let due_in_secs = match params.get("dueIn").and_then(Value::as_str) {
            Some(raw) => {
                let secs = parse_seconds(raw).ok_or_else(|| {
                    TaskSpecError::Duration(format!("dueIn {raw:?} is not a positive duration"))
                })?;
                if secs > 365 * 86_400 {
                    return Err(TaskSpecError::Duration(
                        "dueIn may not exceed one year".into(),
                    ));
                }
                Some(secs)
            }
            None => None,
        };
        let due_at = match params.get("dueAt").and_then(Value::as_str) {
            Some(raw) => Some(
                DateTime::parse_from_rfc3339(raw)
                    .map(|dt| dt.with_timezone(&Utc))
                    .map_err(|_| {
                        TaskSpecError::Duration(format!("dueAt {raw:?} is not an RFC3339 instant"))
                    })?,
            ),
            None => None,
        };
        if due_in_secs.is_some() && due_at.is_some() {
            return Err(TaskSpecError::Duration(
                "set dueIn or dueAt, not both".into(),
            ));
        }
        let expires_raw = params
            .get("expiresIn")
            .and_then(Value::as_str)
            .ok_or_else(|| TaskSpecError::Duration("expiresIn is required".into()))?;
        let expires_in_secs = parse_seconds(expires_raw).ok_or_else(|| {
            TaskSpecError::Duration(format!(
                "expiresIn {expires_raw:?} is not a positive duration"
            ))
        })?;
        if expires_in_secs > 365 * 86_400 {
            return Err(TaskSpecError::Duration(
                "expiresIn may not exceed one year".into(),
            ));
        }
        let expires_on = ExpiryAction::parse(params.get("onExpiry").and_then(Value::as_str));

        let fields: Vec<FormField> = match params.get("fields") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|e| TaskSpecError::Form(format!("fields are invalid: {e}")))?,
        };
        validate_fields(&fields)?;
        let checklist: Vec<String> = match params.get("checklist") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|e| TaskSpecError::Form(format!("checklist is invalid: {e}")))?,
        };
        if checklist.len() > 100 {
            return Err(TaskSpecError::Form(
                "checklist accepts at most 100 items".into(),
            ));
        }
        let evidence: EvidenceRules = match params.get("evidence") {
            None | Some(Value::Null) => EvidenceRules::default(),
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|e| TaskSpecError::Form(format!("evidence is invalid: {e}")))?,
        };
        validate_evidence(&evidence, &fields)?;

        Ok(Self {
            title,
            instructions,
            assignee: AssigneeRule {
                kind,
                user_id,
                role,
            },
            due_in_secs,
            due_at,
            expires_in_secs,
            expires_on,
            fields,
            checklist,
            evidence,
        })
    }

    /// Concrete due and expiry instants for a task created at `now`.
    pub fn schedule(&self, now: DateTime<Utc>) -> (Option<DateTime<Utc>>, DateTime<Utc>) {
        let due = self
            .due_at
            .or_else(|| self.due_in_secs.map(|s| now + Duration::seconds(s)));
        let expires_at = now + Duration::seconds(self.expires_in_secs);
        (due, expires_at)
    }
}

fn valid_field_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && key.len() <= 64
}

fn validate_fields(fields: &[FormField]) -> Result<(), TaskSpecError> {
    if fields.len() > 40 {
        return Err(TaskSpecError::Form(
            "fields accepts at most 40 declared fields".into(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for field in fields {
        if !valid_field_key(&field.key) {
            return Err(TaskSpecError::Form(format!(
                "field key {:?} must be a lowercase snake_case identifier",
                field.key
            )));
        }
        if !seen.insert(field.key.as_str()) {
            return Err(TaskSpecError::Form(format!(
                "duplicate field key {:?}",
                field.key
            )));
        }
        if field.kind == FormFieldKind::Select {
            if field.options.is_empty() || field.options.len() > 50 {
                return Err(TaskSpecError::Form(format!(
                    "select field {:?} must declare 1..=50 options",
                    field.key
                )));
            }
        } else if !field.options.is_empty() {
            return Err(TaskSpecError::Form(format!(
                "field {:?} is {} and may not declare options",
                field.key,
                field.kind.as_str()
            )));
        }
    }
    Ok(())
}

fn validate_evidence(evidence: &EvidenceRules, fields: &[FormField]) -> Result<(), TaskSpecError> {
    if evidence.min_attachments > 20 {
        return Err(TaskSpecError::Form(
            "evidence.minAttachments accepts at most 20".into(),
        ));
    }
    if evidence.required_fields.len() > 40 {
        return Err(TaskSpecError::Form(
            "evidence.requiredFields accepts at most 40 entries".into(),
        ));
    }
    for key in &evidence.required_fields {
        if !fields.iter().any(|f| f.key == *key) {
            return Err(TaskSpecError::Form(format!(
                "evidence.requiredFields names undeclared field {key:?}"
            )));
        }
    }
    Ok(())
}

/// A completion payload submitted by an entitled member.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCompletion {
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub files: Vec<Uuid>,
}

/// Validates a completion payload against the task's form and evidence
/// rules. The route additionally verifies every file id names a clean
/// attachment in the same organisation (the existing scan gate).
pub fn validate_completion(
    fields: &[FormField],
    evidence: &EvidenceRules,
    completion: &TaskCompletion,
) -> Result<(), String> {
    if let Some(note) = &completion.note {
        if note.chars().count() > 4000 {
            return Err("note may be at most 4000 characters".into());
        }
    }
    if evidence.require_note
        && completion
            .note
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        return Err("this task requires a completion note".into());
    }
    if completion.files.len() > 20 {
        return Err("a completion may reference at most 20 files".into());
    }
    let distinct_files: std::collections::BTreeSet<Uuid> =
        completion.files.iter().copied().collect();
    if distinct_files.len() < evidence.min_attachments as usize {
        return Err(format!(
            "this task requires at least {} distinct attached file(s)",
            evidence.min_attachments
        ));
    }
    if completion.files.iter().any(|id| *id == Uuid::nil()) {
        return Err("file ids must be real attachment UUIDs".into());
    }
    for key in completion.fields.keys() {
        if !fields.iter().any(|f| f.key == *key) {
            return Err(format!("field {key:?} is not declared on this task"));
        }
    }
    for field in fields {
        let required = field.required || evidence.required_fields.contains(&field.key);
        match completion.fields.get(&field.key) {
            None | Some(Value::Null) => {
                if required && field.kind != FormFieldKind::Checkbox {
                    return Err(format!("field {:?} is required", field.key));
                }
                if required && field.kind == FormFieldKind::Checkbox {
                    return Err(format!("field {:?} must be checked", field.key));
                }
                if !required && field.kind == FormFieldKind::Checkbox {
                    continue;
                }
            }
            Some(value) => {
                validate_field_value(field, value)?;
                if field.kind == FormFieldKind::Checkbox
                    && required
                    && value.as_bool() != Some(true)
                {
                    return Err(format!("field {:?} must be checked", field.key));
                }
            }
        }
    }
    Ok(())
}

fn validate_field_value(field: &FormField, value: &Value) -> Result<(), String> {
    let bad = |what: &str| format!("field {:?} {what}", field.key);
    match field.kind {
        FormFieldKind::Text => match value.as_str() {
            Some(s) if s.chars().count() <= 4000 => Ok(()),
            _ => Err(bad("must be a string of at most 4000 characters")),
        },
        FormFieldKind::LongText => match value.as_str() {
            Some(s) if s.chars().count() <= 50_000 => Ok(()),
            _ => Err(bad("must be a string of at most 50000 characters")),
        },
        FormFieldKind::Number => match value.as_f64() {
            Some(n) if n.is_finite() => Ok(()),
            _ => Err(bad("must be a number")),
        },
        FormFieldKind::Date => match value.as_str() {
            Some(s) if chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() => Ok(()),
            _ => Err(bad("must be a YYYY-MM-DD date")),
        },
        FormFieldKind::Select => match value.as_str() {
            Some(s) if field.options.iter().any(|o| o == s) => Ok(()),
            _ => Err(bad("must be one of the declared options")),
        },
        FormFieldKind::Checkbox => match value.as_bool() {
            Some(_) => Ok(()),
            None => Err(bad("must be a boolean")),
        },
        FormFieldKind::User => match value.as_str().and_then(|s| Uuid::parse_str(s).ok()) {
            Some(id) if id != Uuid::nil() => Ok(()),
            _ => Err(bad("must be a user UUID")),
        },
        FormFieldKind::Record => match value {
            Value::Object(map) => {
                let kind = map.get("kind").and_then(Value::as_str).unwrap_or("");
                let id = map
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok());
                if matches!(
                    kind,
                    "ticket"
                        | "client"
                        | "asset"
                        | "user"
                        | "invoice"
                        | "contract"
                        | "stock_item"
                        | "tool_kit"
                        | "tool_checkout"
                        | "loan"
                        | "document"
                        | "kb_article"
                        | "sign_off"
                ) && id.is_some()
                {
                    Ok(())
                } else {
                    Err(bad("must be {kind, id} naming a known record kind"))
                }
            }
            _ => Err(bad("must be a {kind, id} record reference")),
        },
        FormFieldKind::Attachment => match value.as_array() {
            Some(items) if items.len() <= 20 => {
                if items.iter().all(|v| {
                    v.as_str()
                        .and_then(|s| Uuid::parse_str(s).ok())
                        .is_some_and(|id| id != Uuid::nil())
                }) {
                    Ok(())
                } else {
                    Err(bad("must be an array of attachment UUIDs"))
                }
            }
            _ => Err(bad("must be an array of at most 20 attachment UUIDs")),
        },
    }
}

/// Validates a waiver reason.
pub fn validate_waiver(reason: &str) -> Result<(), String> {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return Err("a waiver requires a reason".into());
    }
    if trimmed.chars().count() > 2000 {
        return Err("a waiver reason may be at most 2000 characters".into());
    }
    Ok(())
}

/// A stored task's terminal state, as needed by [`entitled`] and the wake
/// path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Open,
    Completed,
    Waived,
    Expired,
    Cancelled,
}

impl TaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Completed => "completed",
            Self::Waived => "waived",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "open" => Some(Self::Open),
            "completed" => Some(Self::Completed),
            "waived" => Some(Self::Waived),
            "expired" => Some(Self::Expired),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }
}

/// The entitlement check for completing or waiving a task: a named assignee,
/// a holder of the assigned role, or any member for `any` tasks. Admins do
/// not bypass entitlement: a task is someone's work, not a permission.
pub fn entitled(
    user_id: Uuid,
    role_names: &[String],
    assignee_user_id: Option<Uuid>,
    assignee_role: Option<&str>,
) -> bool {
    if let Some(target) = assignee_user_id {
        return target == user_id;
    }
    if let Some(role) = assignee_role {
        if role == "*" {
            return true;
        }
        let wanted = role.to_lowercase();
        return role_names.iter().any(|name| name.to_lowercase() == wanted);
    }
    // No user and no role = an unassigned/any-eligible task.
    true
}

/// The output a completed/waived/expired `human.task` produces, addressed
/// by downstream `$ref`/conditions.
#[allow(clippy::too_many_arguments)]
pub fn task_output(
    task_id: Uuid,
    status: TaskStatus,
    completed_by: Option<Uuid>,
    completed_at: Option<DateTime<Utc>>,
    note: Option<&str>,
    fields: &Value,
    files: &[Uuid],
    waiver_reason: Option<&str>,
) -> Value {
    json!({
        "taskId": task_id,
        "status": status.as_str(),
        "outcome": status.as_str(),
        "completedBy": completed_by,
        "completedAt": completed_at,
        "note": note,
        "fields": fields,
        "files": files,
        "waiverReason": waiver_reason,
    })
}

/// The task preview a simulation returns without creating a row or sending
/// a notification.
pub fn preview_task(spec: &HumanTaskSpec, now: DateTime<Utc>) -> Value {
    let (due_at, expires_at) = spec.schedule(now);
    json!({
        "preview": true,
        "title": spec.title,
        "instructions": spec.instructions,
        "assignee": {
            "kind": spec.assignee.kind.as_str(),
            "userId": spec.assignee.user_id,
            "role": spec.assignee.role,
        },
        "dueAt": due_at,
        "expiresAt": expires_at,
        "expiresOn": match spec.expires_on {
            ExpiryAction::Fail => "fail",
            ExpiryAction::Continue => "continue",
            ExpiryAction::Route => "route",
        },
        "fields": spec.fields,
        "checklist": spec.checklist,
        "evidence": spec.evidence,
    })
}

/// Small helper for callers converting a run's subject kind to the closed
/// vocabulary without an extra dependency edge.
pub fn subject_kind_name(kind: WorkflowSubjectKind) -> &'static str {
    kind.as_str()
}

/// A marker used by tests reading the subject kind.
pub fn default_subject_kind() -> WorkflowSubjectKind {
    AutomationSubjectKind::Ticket
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> Value {
        json!({
            "title": "Confirm backup restore",
            "instructions": "Restore the latest snapshot and confirm integrity.",
            "assignee": { "kind": "role", "role": "technician" },
            "dueIn": "24h",
            "expiresIn": "72h",
            "onExpiry": "fail",
            "fields": [
                { "key": "restore_ok", "label": "Restore succeeded", "type": "checkbox", "required": true },
                { "key": "notes", "type": "long_text" },
                { "key": "method", "type": "select", "options": ["snapshot", "bare-metal"] }
            ],
            "evidence": { "requireNote": true, "minAttachments": 1, "requiredFields": ["method"] }
        })
    }

    #[test]
    fn spec_decodes_the_full_human_task_contract() {
        let spec = HumanTaskSpec::from_params(&params()).unwrap();
        assert_eq!(spec.title, "Confirm backup restore");
        assert_eq!(spec.assignee.kind, AssigneeKind::Role);
        assert_eq!(spec.assignee.role.as_deref(), Some("technician"));
        assert_eq!(spec.due_in_secs, Some(86_400));
        assert_eq!(spec.expires_in_secs, 259_200);
        assert_eq!(spec.expires_on, ExpiryAction::Fail);
        assert_eq!(spec.fields.len(), 3);
        assert!(spec.evidence.require_note);
        assert_eq!(spec.evidence.min_attachments, 1);
        let now = Utc::now();
        let (due, expires) = spec.schedule(now);
        assert_eq!(due, Some(now + Duration::seconds(86_400)));
        assert_eq!(expires, now + Duration::seconds(259_200));
    }

    #[test]
    fn bad_assignee_and_shape_are_refused() {
        let mut p = params();
        p["assignee"] = json!({ "kind": "user" });
        assert!(HumanTaskSpec::from_params(&p).is_err());
        p["assignee"] =
            json!({ "kind": "role", "role": "tech", "userId": Uuid::now_v7().to_string() });
        assert!(HumanTaskSpec::from_params(&p).is_err());
        p["assignee"] = json!({ "kind": "starter" });
        assert!(HumanTaskSpec::from_params(&p).is_ok());
        let mut p = params();
        p["expiresIn"] = json!("not-a-duration");
        assert!(HumanTaskSpec::from_params(&p).is_err());
        let mut p = params();
        p["evidence"]["requiredFields"] = json!(["missing"]);
        assert!(HumanTaskSpec::from_params(&p).is_err());
    }

    #[test]
    fn completion_validation_enforces_fields_evidence_and_files() {
        let spec = HumanTaskSpec::from_params(&params()).unwrap();
        let file = Uuid::now_v7();
        let ok = TaskCompletion {
            note: Some("verified".into()),
            fields: BTreeMap::from([
                ("restore_ok".to_string(), json!(true)),
                ("method".to_string(), json!("snapshot")),
            ]),
            files: vec![file],
        };
        validate_completion(&spec.fields, &spec.evidence, &ok).unwrap();

        let mut missing_note = ok.clone();
        missing_note.note = None;
        assert!(validate_completion(&spec.fields, &spec.evidence, &missing_note).is_err());

        let mut no_file = ok.clone();
        no_file.files.clear();
        assert!(validate_completion(&spec.fields, &spec.evidence, &no_file).is_err());

        let mut bad_select = ok.clone();
        bad_select
            .fields
            .insert("method".into(), json!("telepathy"));
        assert!(validate_completion(&spec.fields, &spec.evidence, &bad_select).is_err());

        let mut unknown = ok.clone();
        unknown.fields.insert("extra".into(), json!(1));
        assert!(validate_completion(&spec.fields, &spec.evidence, &unknown).is_err());

        let mut unchecked = ok;
        unchecked.fields.insert("restore_ok".into(), json!(false));
        assert!(validate_completion(&spec.fields, &spec.evidence, &unchecked).is_err());
    }

    #[test]
    fn waiver_requires_a_real_reason() {
        assert!(validate_waiver("   ").is_err());
        assert!(validate_waiver(&"x".repeat(2001)).is_err());
        assert!(validate_waiver("client declined on-site visit").is_ok());
    }

    #[test]
    fn entitlement_matches_user_role_or_any() {
        let user = Uuid::now_v7();
        let other = Uuid::now_v7();
        assert!(entitled(user, &[], Some(user), None));
        assert!(!entitled(other, &[], Some(user), None));
        assert!(entitled(
            user,
            &["Technician".into()],
            None,
            Some("technician")
        ));
        assert!(!entitled(
            user,
            &["Dispatcher".into()],
            None,
            Some("technician")
        ));
        assert!(entitled(user, &[], None, None));
        assert!(entitled(user, &[], None, Some("*")));
    }

    #[test]
    fn task_output_is_addressable() {
        let id = Uuid::now_v7();
        let by = Uuid::now_v7();
        let now = Utc::now();
        let out = task_output(
            id,
            TaskStatus::Completed,
            Some(by),
            Some(now),
            Some("done"),
            &json!({"restore_ok": true}),
            &[],
            None,
        );
        assert_eq!(out["taskId"], json!(id.to_string()));
        assert_eq!(out["status"], json!("completed"));
        assert_eq!(out["completedBy"], json!(by.to_string()));
        assert_eq!(out["fields"]["restore_ok"], json!(true));
    }

    #[test]
    fn preview_does_not_claim_to_be_a_real_task() {
        let spec = HumanTaskSpec::from_params(&params()).unwrap();
        let p = preview_task(&spec, Utc::now());
        assert_eq!(p["preview"], json!(true));
        assert_eq!(p["assignee"]["kind"], json!("role"));
    }
    #[test]
    fn durations_reject_non_char_boundaries_overflow_and_huge_due() {
        let mut p = params();
        p["expiresIn"] = json!("é");
        assert!(matches!(
            HumanTaskSpec::from_params(&p),
            Err(TaskSpecError::Duration(_))
        ));
        let mut p = params();
        p["expiresIn"] = json!("5124095576030432h");
        assert!(HumanTaskSpec::from_params(&p).is_err());
        let mut p = params();
        p["dueIn"] = json!("9223372036854775807");
        assert!(HumanTaskSpec::from_params(&p).is_err());
        let mut p = params();
        p["dueIn"] = json!("366d");
        assert!(HumanTaskSpec::from_params(&p).is_err());
        let mut p = params();
        p["dueIn"] = json!("24h");
        assert!(HumanTaskSpec::from_params(&p).is_ok());
    }

    #[test]
    fn min_attachments_counts_distinct_files() {
        let mut p = params();
        p["evidence"]["minAttachments"] = json!(2);
        let spec = HumanTaskSpec::from_params(&p).unwrap();
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let mut duplicate = TaskCompletion {
            note: Some("verified".into()),
            fields: BTreeMap::from([
                ("restore_ok".to_string(), json!(true)),
                ("method".to_string(), json!("snapshot")),
            ]),
            files: vec![a, a],
        };
        assert!(validate_completion(&spec.fields, &spec.evidence, &duplicate).is_err());
        duplicate.files = vec![a, b];
        validate_completion(&spec.fields, &spec.evidence, &duplicate).unwrap();
    }

    #[test]
    fn record_fields_accept_equipment_and_document_kinds() {
        let fields = vec![FormField {
            key: "record".into(),
            label: None,
            kind: FormFieldKind::Record,
            required: true,
            options: vec![],
            description: None,
        }];
        for kind in [
            "asset",
            "stock_item",
            "tool_kit",
            "tool_checkout",
            "loan",
            "document",
            "kb_article",
            "sign_off",
        ] {
            let completion = TaskCompletion {
                note: None,
                fields: BTreeMap::from([(
                    "record".to_string(),
                    json!({ "kind": kind, "id": Uuid::now_v7().to_string() }),
                )]),
                files: vec![],
            };
            validate_completion(&fields, &EvidenceRules::default(), &completion)
                .unwrap_or_else(|e| panic!("{kind} should validate: {e}"));
        }
        let bad = TaskCompletion {
            note: None,
            fields: BTreeMap::from([(
                "record".to_string(),
                json!({ "kind": "not_a_record", "id": Uuid::now_v7().to_string() }),
            )]),
            files: vec![],
        };
        assert!(validate_completion(&fields, &EvidenceRules::default(), &bad).is_err());
    }
}
