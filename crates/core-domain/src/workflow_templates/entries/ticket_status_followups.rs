//! Default ticket status side-effect example (issue #559).
//!
//! Triggers on `ticket.status_changed` and runs the editable follow-up only
//! when the ticket enters the waiting category. Core transition validation,
//! WIP caps, permissions and audit stay in the ticket service.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, TICKET_STATUS_FOLLOWUPS_KEY};
use serde_json::{json, Value};

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn document() -> Value {
    let inputs = json!([
        {
            "key": "waiting_note",
            "label": "Internal note",
            "type": "long_text",
            "required": false,
            "default": "Ticket is waiting on the client. Follow up if there is no reply.",
            "description": "Internal note added when a ticket enters the waiting category."
        },
        {
            "key": "waiting_checklist_item",
            "label": "Checklist item",
            "type": "text",
            "required": false,
            "default": "Follow up with the client",
            "description": "Checklist item added when a ticket enters the waiting category."
        },
        {
            "key": "notify_user_id",
            "label": "Notify user",
            "type": "user",
            "required": false,
            "description": "Optional staff user to notify in-app when the ticket starts waiting."
        },
        {
            "key": "notify_title",
            "label": "Notification title",
            "type": "text",
            "required": false,
            "default": "Ticket waiting on client",
            "description": "Title of the optional notification."
        },
        {
            "key": "notify_body",
            "label": "Notification body",
            "type": "long_text",
            "required": false,
            "default": "A ticket moved to waiting on the client.",
            "description": "Body of the optional notification."
        }
    ]);
    json!({
        "version": "1",
        "loop_max_depth": 1,
        "execution_mode": "deterministic",
        "subject_kinds": ["ticket"],
        "duplicate_policy": "refuse_active",
        "inputs": inputs,
        "nodes": [
            { "id": "is_waiting", "node_type": "field.equals", "params": { "field": "event.to_category", "value": "waiting" } },
            { "id": "branch_waiting", "node_type": "flow.branch", "params": { "condition": "is_waiting" } },
            { "id": "check_notify_user", "node_type": "field.isEmpty", "params": { "field": "inputs.notify_user_id" } },
            { "id": "branch_notify_user", "node_type": "flow.branch", "params": { "condition": "check_notify_user" } },
            {
                "id": "notify_waiting",
                "node_type": "notification.send",
                "params": {
                    "userIds": [input_ref("notify_user_id")],
                    "kind": "ticket_update",
                    "title": input_ref("notify_title"),
                    "body": input_ref("notify_body")
                }
            },
            { "id": "add_note", "node_type": "ticket.internalNote", "params": { "body": input_ref("waiting_note") } },
            { "id": "add_checklist", "node_type": "ticket.addChecklistItem", "params": { "text": input_ref("waiting_checklist_item") } },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ],
        "edges": [
            { "from": "is_waiting", "to": "branch_waiting" },
            { "from": "branch_waiting", "to": "check_notify_user", "label": "true" },
            { "from": "branch_waiting", "to": "stop", "label": "false" },
            { "from": "check_notify_user", "to": "branch_notify_user" },
            { "from": "branch_notify_user", "to": "add_note", "label": "true" },
            { "from": "branch_notify_user", "to": "notify_waiting", "label": "false" },
            { "from": "notify_waiting", "to": "add_note" },
            { "from": "add_note", "to": "add_checklist" },
            { "from": "add_checklist", "to": "stop" }
        ]
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: TICKET_STATUS_FOLLOWUPS_KEY.into(),
        version: 1,
        name: "Ticket status follow-ups".into(),
        description: "Example status side effects: when a ticket enters the waiting category, add a note and checklist item and optionally notify a user. Core transition rules, WIP caps and permissions stay in the ticket service.".into(),
        category: "tickets".into(),
        tags: vec!["default".into(), "ticket".into(), "status".into(), "follow-up".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.status_changed".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Continue only when the ticket moves into the waiting category".into(),
            "Optionally notify a user".into(),
            "Add an internal note and checklist item, then stop".into(),
        ],
        version_notes: "Initial default ticket status follow-up example.".into(),
        install_by_default: true,
        external_side_effects: true,
        document,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::WorkflowDocument;

    #[test]
    fn status_followups_only_run_for_the_waiting_category() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, TICKET_STATUS_FOLLOWUPS_KEY);
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.status_changed"));
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        assert!(!doc.uses_ai());
        let condition = doc.node("is_waiting").expect("waiting condition");
        assert_eq!(condition.params["field"], "event.to_category");
        assert_eq!(condition.params["value"], "waiting");
        for required in ["ticket.internalNote", "ticket.addChecklistItem", "notification.send"] {
            assert!(doc.nodes.iter().any(|n| n.node_type == required), "missing {required}");
        }
    }
}
