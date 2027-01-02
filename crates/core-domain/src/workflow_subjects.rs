//! The closed workflow-subject vocabulary and typed manual inputs.
//!
//! A workflow acts on a SUBJECT. The original engine admitted only `ticket`
//! and `board`; the standard MSP workflows also act on clients, their
//! assets, staff users, invoices, contracts and the organisation itself
//! (for example a monthly close over a billing period). This module is the
//! one registry every layer reads: storage CHECK constraints, authoring
//! validation, event-trigger matching, record-view queries and the manual
//! run boundary all resolve a subject kind through [`descriptor`].
//!
//! Pure and I/O-free: subject LOOKUP and permission checks stay in core-api
//! (the org-scoped service seam); this module owns the vocabulary, the
//! closed trigger-filter shape and manual-input validation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::automations::AutomationSubjectKind;

/// The closed vocabulary of workflow subjects. Alias kept so callers can
/// name the expanded model without depending on automations.
pub type WorkflowSubjectKind = AutomationSubjectKind;
use crate::policy::{Action, Module};

/// A subject kind's complete contract. Kept as a struct rather than a
/// match in each caller so the storage constraint, trigger matcher, record
/// view and permission gate cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubjectDescriptor {
    pub kind: AutomationSubjectKind,
    /// Human label used in pickers and errors.
    pub label: &'static str,
    /// One-line explanation of what the subject scopes.
    pub description: &'static str,
    /// Payload fields that identify a subject of this kind on an event, in
    /// precedence order. Empty for `organization` (an org-wide subject has
    /// no record id).
    pub event_id_fields: &'static [&'static str],
    /// Payload path that carries the subject's client for ClientScope
    /// visibility checks, when the subject belongs to one.
    pub client_id_field: Option<&'static str>,
    /// The permission module a caller needs to look the subject up.
    pub module: Module,
    /// The action a caller needs to start or open a workflow on it.
    pub action: Action,
    /// Key a record view uses to ask for workflows applicable to a record.
    pub record_view: &'static str,
    /// Whether a subject id is required (false only for organization).
    pub requires_id: bool,
}

/// The canonical registry of all admitted subject kinds.
pub const ALL: [AutomationSubjectKind; 8] = AutomationSubjectKind::ALL;

/// How each subject kind is looked up and scoped.
pub fn descriptor(kind: AutomationSubjectKind) -> SubjectDescriptor {
    match kind {
        AutomationSubjectKind::Ticket => SubjectDescriptor {
            kind,
            label: "Ticket",
            description: "A ticket on a board, optionally scoped to its client.",
            event_id_fields: &["ticket_id", "subject.ticket_id"],
            client_id_field: Some("client_id"),
            module: Module::Tickets,
            action: Action::Edit,
            record_view: "ticket",
            requires_id: true,
        },
        AutomationSubjectKind::Board => SubjectDescriptor {
            kind,
            label: "Board",
            description: "A board as a scope, including tickets not yet attached to a record.",
            event_id_fields: &["board_id", "subject.board_id"],
            client_id_field: None,
            module: Module::Tickets,
            action: Action::Edit,
            record_view: "board",
            requires_id: true,
        },
        AutomationSubjectKind::Client => SubjectDescriptor {
            kind,
            label: "Client",
            description: "A client or site company record.",
            event_id_fields: &["client_id", "subject.client_id"],
            client_id_field: Some("client_id"),
            module: Module::Clients,
            action: Action::Edit,
            record_view: "client",
            requires_id: true,
        },
        AutomationSubjectKind::Asset => SubjectDescriptor {
            kind,
            label: "Asset",
            description: "A device, configuration item or tracked asset, scoped to its client.",
            event_id_fields: &["asset_id", "device_asset_id", "subject.asset_id"],
            client_id_field: Some("client_id"),
            module: Module::Clients,
            action: Action::Edit,
            record_view: "asset",
            requires_id: true,
        },
        AutomationSubjectKind::User => SubjectDescriptor {
            kind,
            label: "User",
            description: "A staff member in the organisation.",
            event_id_fields: &["user_id", "subject.user_id"],
            client_id_field: None,
            module: Module::Admin,
            action: Action::Edit,
            record_view: "user",
            requires_id: true,
        },
        AutomationSubjectKind::Invoice => SubjectDescriptor {
            kind,
            label: "Invoice",
            description: "An invoice, optionally scoped to its client.",
            event_id_fields: &["invoice_id", "subject.invoice_id"],
            client_id_field: Some("client_id"),
            module: Module::Invoicing,
            action: Action::Edit,
            record_view: "invoice",
            requires_id: true,
        },
        AutomationSubjectKind::Contract => SubjectDescriptor {
            kind,
            label: "Contract",
            description: "A client contract, scoped to its client.",
            event_id_fields: &["contract_id", "subject.contract_id"],
            client_id_field: Some("client_id"),
            module: Module::Commercial,
            action: Action::Edit,
            record_view: "contract",
            requires_id: true,
        },
        AutomationSubjectKind::Organization => SubjectDescriptor {
            kind,
            label: "Organisation",
            description: "An org-wide workflow with typed inputs, such as a billing period.",
            event_id_fields: &[],
            client_id_field: None,
            module: Module::Admin,
            action: Action::Edit,
            record_view: "organization",
            requires_id: false,
        },
    }
}

fn lookup<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .filter(|segment| !segment.is_empty())
        .try_fold(value, |current, segment| current.get(segment))
}

/// The record id a payload carries for `kind`, if any.
pub fn event_subject_id(kind: AutomationSubjectKind, payload: &Value) -> Option<Uuid> {
    descriptor(kind).event_id_fields.iter().find_map(|field| {
        lookup(payload, field)
            .and_then(Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
    })
}

/// The client id a payload carries for `kind`, if any. A client subject is
/// its own client; other client-scoped subjects read their declared field.
pub fn event_client_id(kind: AutomationSubjectKind, payload: &Value) -> Option<Uuid> {
    if kind == AutomationSubjectKind::Client {
        return event_subject_id(kind, payload);
    }
    let field = descriptor(kind).client_id_field?;
    lookup(payload, field)
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .or_else(|| {
            payload
                .get("subject")
                .and_then(|s| s.get(field))
                .and_then(Value::as_str)
                .and_then(|raw| Uuid::parse_str(raw).ok())
        })
}

/// A closed trigger filter: the filters standard workflows need (a board,
/// a client, or exact payload fields) without admitting arbitrary event
/// strings or SQL. Field values are scalars compared by equality.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTriggerFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<Uuid>,
    /// Exact-match payload fields, addressed by a dotted path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_fields: BTreeMap<String, Value>,
}

impl WorkflowTriggerFilter {
    /// Parses a stored JSONB filter. `{}`/NULL is the empty filter.
    pub fn from_value(value: Option<&Value>) -> Result<Self, String> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        if value.is_null() {
            return Ok(Self::default());
        }
        let filter: Self = serde_json::from_value(value.clone())
            .map_err(|e| format!("trigger_filter is malformed: {e}"))?;
        filter.validate()?;
        Ok(filter)
    }

    /// Validates the closed shape before it is stored.
    pub fn validate(&self) -> Result<(), String> {
        if self.event_fields.len() > 16 {
            return Err("trigger_filter.event_fields accepts at most 16 fields".into());
        }
        for (path, value) in &self.event_fields {
            if path.is_empty() || path.len() > 120 {
                return Err("trigger_filter event field paths must be 1..=120 characters".into());
            }
            if !path.split('.').all(|segment| {
                !segment.is_empty()
                    && segment
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !segment.chars().next().is_some_and(|c| c.is_ascii_digit())
            }) {
                return Err(format!(
                    "trigger_filter field path {path:?} is not a dotted identifier path"
                ));
            }
            let scalar = matches!(
                value,
                Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
            );
            if !scalar {
                return Err(format!(
                    "trigger_filter field {path:?} must compare a scalar value"
                ));
            }
        }
        Ok(())
    }

    /// True when an event payload satisfies every declared filter.
    pub fn matches(&self, subject_kind: AutomationSubjectKind, payload: &Value) -> bool {
        if let Some(board_id) = self.board_id {
            if event_subject_id(AutomationSubjectKind::Board, payload) != Some(board_id) {
                return false;
            }
        }
        if let Some(client_id) = self.client_id {
            if event_client_id(subject_kind, payload) != Some(client_id) {
                return false;
            }
        }
        self.event_fields
            .iter()
            .all(|(path, expected)| lookup(payload, path).is_some_and(|actual| actual == expected))
    }
}

/// The typed field kinds a workflow input may declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowInputType {
    Text,
    LongText,
    Number,
    Boolean,
    Date,
    Select,
    User,
}

impl WorkflowInputType {
    pub const ALL: [WorkflowInputType; 7] = [
        Self::Text,
        Self::LongText,
        Self::Number,
        Self::Boolean,
        Self::Date,
        Self::Select,
        Self::User,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::LongText => "long_text",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Date => "date",
            Self::Select => "select",
            Self::User => "user",
        }
    }
}

/// One typed input a workflow or template declares. Declared on the
/// document (`inputs: [...]`) so the manual run boundary can validate
/// values before anything runs, and the studio can render the form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowInputDef {
    pub key: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(rename = "type")]
    pub kind: WorkflowInputType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

fn valid_input_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && key.len() <= 64
}

/// Validates declared input definitions at author time.
pub fn validate_input_defs(defs: &[WorkflowInputDef]) -> Result<(), String> {
    if defs.len() > 32 {
        return Err("a workflow may declare at most 32 inputs".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for def in defs {
        if !valid_input_key(&def.key) {
            return Err(format!(
                "input key {:?} must be a lowercase snake_case identifier of at most 64 characters",
                def.key
            ));
        }
        if !seen.insert(def.key.as_str()) {
            return Err(format!("duplicate workflow input key {:?}", def.key));
        }
        match def.kind {
            WorkflowInputType::Select => {
                if def.options.is_empty() || def.options.len() > 50 {
                    return Err(format!(
                        "select input {:?} must declare 1..=50 options",
                        def.key
                    ));
                }
                if def.options.iter().any(|o| o.trim().is_empty()) {
                    return Err(format!("select input {:?} has an empty option", def.key));
                }
            }
            _ => {
                if !def.options.is_empty() {
                    return Err(format!(
                        "input {:?} is {} and may not declare options",
                        def.key,
                        def.kind.as_str()
                    ));
                }
            }
        }
        if let Some(default) = &def.default {
            validate_input_value(def, default)?;
        }
    }
    Ok(())
}

fn validate_input_value(def: &WorkflowInputDef, value: &Value) -> Result<(), String> {
    let bad = |what: &str| format!("input {:?} {what}", def.key);
    match def.kind {
        // A single-line text input can carry a migrated email subject; the
        // template editor sets no subject length limit, so neither does this
        // boundary. Node executors still enforce their own field limits.
        WorkflowInputType::Text => match value.as_str() {
            Some(s) if !s.trim().is_empty() => Ok(()),
            _ => Err(bad("must be a non-empty string")),
        },
        WorkflowInputType::LongText => match value.as_str() {
            Some(s) if s.chars().count() <= 64_000 => Ok(()),
            _ => Err(bad("must be a string of at most 64000 characters")),
        },
        WorkflowInputType::Number => match value.as_f64() {
            Some(n) if n.is_finite() => Ok(()),
            _ => Err(bad("must be a number")),
        },
        WorkflowInputType::Boolean => value
            .as_bool()
            .map(|_| ())
            .ok_or_else(|| bad("must be a boolean")),
        WorkflowInputType::Date => match value.as_str() {
            Some(s) if chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() => Ok(()),
            _ => Err(bad("must be a YYYY-MM-DD date")),
        },
        WorkflowInputType::Select => match value.as_str() {
            Some(s) if def.options.iter().any(|o| o == s) => Ok(()),
            _ => Err(bad("must be one of the declared options")),
        },
        WorkflowInputType::User => match value.as_str().and_then(|s| Uuid::parse_str(s).ok()) {
            Some(uuid) if uuid != Uuid::nil() => Ok(()),
            _ => Err(bad("must be a user UUID")),
        },
    }
}

/// Validates a manual-start input object against the document's declared
/// inputs and returns the normalized map (defaults applied, unknown keys
/// refused). A workflow with no declared inputs accepts `{}` or `null`.
pub fn validate_inputs(
    defs: &[WorkflowInputDef],
    provided: Option<&Value>,
) -> Result<BTreeMap<String, Value>, String> {
    validate_input_defs(defs)?;
    let object = match provided {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err("inputs must be a JSON object".into()),
    };
    for key in object.keys() {
        if !defs.iter().any(|d| d.key == *key) {
            return Err(format!("input {key:?} is not declared by this workflow"));
        }
    }
    let mut out = BTreeMap::new();
    for def in defs {
        match object.get(&def.key) {
            Some(value) if !value.is_null() => {
                validate_input_value(def, value)?;
                out.insert(def.key.clone(), value.clone());
            }
            _ => {
                if let Some(default) = &def.default {
                    out.insert(def.key.clone(), default.clone());
                } else if def.required {
                    return Err(format!("input {:?} is required", def.key));
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id() -> Uuid {
        Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0)
    }

    #[test]
    fn every_subject_kind_round_trips_and_has_a_descriptor() {
        for kind in ALL {
            let parsed = AutomationSubjectKind::parse(kind.as_str()).expect("parses");
            assert_eq!(parsed, kind);
            assert_eq!(AutomationSubjectKind::from_db(Some(kind.as_str())), kind);
            let d = descriptor(kind);
            assert_eq!(d.kind, kind);
            assert!(!d.label.is_empty());
            assert!(d.event_id_fields.len() <= 3);
            if kind == AutomationSubjectKind::Organization {
                assert!(!d.requires_id);
                assert!(d.event_id_fields.is_empty());
            } else {
                assert!(d.requires_id);
                assert!(!d.event_id_fields.is_empty());
            }
        }
        assert_eq!(
            AutomationSubjectKind::from_db(Some("bogus")),
            AutomationSubjectKind::Ticket
        );
        assert_eq!(
            AutomationSubjectKind::from_db(None),
            AutomationSubjectKind::Ticket
        );
    }

    #[test]
    fn subject_and_client_ids_are_extracted_from_payloads() {
        let id = id();
        let payload = json!({ "ticket_id": id.to_string(), "client_id": id.to_string(), "asset_id": id.to_string() });
        assert_eq!(
            event_subject_id(AutomationSubjectKind::Ticket, &payload),
            Some(id)
        );
        assert_eq!(
            event_client_id(AutomationSubjectKind::Ticket, &payload),
            Some(id)
        );
        assert_eq!(
            event_client_id(AutomationSubjectKind::Client, &payload),
            Some(id)
        );
        let nested =
            json!({ "subject": { "invoice_id": id.to_string(), "client_id": id.to_string() } });
        assert_eq!(
            event_subject_id(AutomationSubjectKind::Invoice, &nested),
            Some(id)
        );
        assert_eq!(
            event_client_id(AutomationSubjectKind::Invoice, &nested),
            Some(id)
        );
        assert_eq!(
            event_subject_id(AutomationSubjectKind::Organization, &payload),
            None
        );
    }

    #[test]
    fn trigger_filters_are_closed_and_match_exact_values() {
        let board = id();
        let filter = WorkflowTriggerFilter {
            board_id: Some(board),
            client_id: None,
            event_fields: BTreeMap::from([("priority".to_string(), json!("p1"))]),
        };
        filter.validate().unwrap();
        assert!(filter.matches(
            AutomationSubjectKind::Ticket,
            &json!({ "ticket_id": id(), "board_id": board, "priority": "p1" })
        ));
        assert!(!filter.matches(
            AutomationSubjectKind::Ticket,
            &json!({ "ticket_id": id(), "board_id": board, "priority": "p2" })
        ));
        let bad_path = WorkflowTriggerFilter {
            event_fields: BTreeMap::from([("a; drop table".to_string(), json!("x"))]),
            ..Default::default()
        };
        assert!(bad_path.validate().is_err());
        let nested_value = WorkflowTriggerFilter {
            event_fields: BTreeMap::from([("a".to_string(), json!({"nested": true}))]),
            ..Default::default()
        };
        assert!(nested_value.validate().is_err());
        let unknown = serde_json::from_value::<WorkflowTriggerFilter>(json!({ "sql": "1=1" }));
        assert!(unknown.is_err());
    }

    fn defs() -> Vec<WorkflowInputDef> {
        vec![
            WorkflowInputDef {
                key: "period".into(),
                label: Some("Billing period".into()),
                kind: WorkflowInputType::Text,
                required: true,
                description: None,
                options: vec![],
                default: None,
            },
            WorkflowInputDef {
                key: "approver".into(),
                label: None,
                kind: WorkflowInputType::User,
                required: false,
                description: None,
                options: vec![],
                default: None,
            },
            WorkflowInputDef {
                key: "mode".into(),
                label: None,
                kind: WorkflowInputType::Select,
                required: false,
                description: None,
                options: vec!["draft".into(), "final".into()],
                default: Some(json!("draft")),
            },
        ]
    }

    #[test]
    fn input_definitions_validate_and_values_apply_defaults() {
        let defs = defs();
        validate_input_defs(&defs).unwrap();
        let validated = validate_inputs(
            &defs,
            Some(&json!({ "period": "2026-12", "approver": id().to_string() })),
        )
        .unwrap();
        assert_eq!(validated.get("period"), Some(&json!("2026-12")));
        assert_eq!(validated.get("mode"), Some(&json!("draft")));
        assert!(validate_inputs(&defs, Some(&json!({}))).is_err());
        assert!(validate_inputs(
            &defs,
            Some(&json!({ "period": "2026-12", "mode": "other" }))
        )
        .is_err());
        assert!(validate_inputs(
            &defs,
            Some(&json!({ "period": "2026-12", "approver": "nope" }))
        )
        .is_err());
        assert!(validate_inputs(&defs, Some(&json!({ "period": "2026-12", "extra": 1 }))).is_err());
        assert!(validate_inputs(&defs, Some(&json!("not object"))).is_err());
    }

    #[test]
    fn text_inputs_preserve_template_sized_subjects() {
        let mut long_subject = defs();
        long_subject[0].default = Some(json!("S".repeat(64_500)));
        validate_input_defs(&long_subject)
            .expect("a stored template subject may exceed 64000 chars");

        let mut long_body = defs();
        long_body[0].kind = WorkflowInputType::LongText;
        long_body[0].default = Some(json!("B".repeat(64_001)));
        assert!(validate_input_defs(&long_body).is_err());
    }

    #[test]
    fn input_definition_shape_is_checked() {
        let mut bad = defs();
        bad.push(bad[0].clone());
        assert!(validate_input_defs(&bad).is_err());
        let mut bad_key = defs();
        bad_key[0].key = "Bad-Key".into();
        assert!(validate_input_defs(&bad_key).is_err());
        let mut bad_select = defs();
        bad_select[2].options.clear();
        assert!(validate_input_defs(&bad_select).is_err());
    }
}
