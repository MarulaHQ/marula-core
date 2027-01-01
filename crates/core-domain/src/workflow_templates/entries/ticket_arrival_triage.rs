//! Default ticket arrival triage template (issue #559).
//!
//! A safe, editable example on `ticket.created`: every configuration input is
//! optional, so the seeded copy only leaves an internal note and a checklist
//! item until an admin supplies an assignee, priority, tag, notification
//! recipient or email recipient. Clone it per board and set the trigger's
//! board filter to scope the arrival rules.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, TICKET_ARRIVAL_TRIAGE_KEY};
use serde_json::{json, Value};

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn document() -> Value {
    let inputs = json!([
        {
            "key": "assignee_id",
            "label": "Assign to user",
            "type": "user",
            "required": false,
            "description": "Optional staff user to assign the new ticket to."
        },
        {
            "key": "priority",
            "label": "Set priority",
            "type": "select",
            "required": false,
            "options": ["p1", "p2", "p3", "p4"],
            "description": "Optional priority tier to apply on arrival."
        },
        {
            "key": "tag",
            "label": "Set tag",
            "type": "text",
            "required": false,
            "description": "Optional tag name to replace the ticket's tags with."
        },
        {
            "key": "internal_note",
            "label": "Internal note",
            "type": "long_text",
            "required": false,
            "default": "New ticket arrived. Triage the request, assign an owner, and confirm the first response.",
            "description": "Internal note added to every new ticket."
        },
        {
            "key": "checklist_item",
            "label": "Checklist item",
            "type": "text",
            "required": false,
            "default": "Assign an owner and confirm the first response",
            "description": "Checklist item appended on arrival."
        },
        {
            "key": "notify_user_id",
            "label": "Notify user",
            "type": "user",
            "required": false,
            "description": "Optional staff user to notify in-app."
        },
        {
            "key": "notify_title",
            "label": "Notification title",
            "type": "text",
            "required": false,
            "default": "New ticket needs triage",
            "description": "Title of the optional in-app notification."
        },
        {
            "key": "notify_body",
            "label": "Notification body",
            "type": "long_text",
            "required": false,
            "default": "A new ticket arrived and needs triage.",
            "description": "Body of the optional in-app notification."
        },
        {
            "key": "notify_email",
            "label": "Email recipient",
            "type": "text",
            "required": false,
            "description": "Optional email address to notify of the new ticket."
        },
        {
            "key": "email_subject",
            "label": "Email subject",
            "type": "text",
            "required": false,
            "default": "New ticket received",
            "description": "Subject of the optional arrival email."
        },
        {
            "key": "email_body",
            "label": "Email body",
            "type": "long_text",
            "required": false,
            "default": "A new ticket was received and is being triaged.",
            "description": "Body of the optional arrival email."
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
            { "id": "check_assignee", "node_type": "field.isEmpty", "params": { "field": "inputs.assignee_id" } },
            { "id": "branch_assignee", "node_type": "flow.branch", "params": { "condition": "check_assignee" } },
            { "id": "assign_ticket", "node_type": "ticket.assign", "params": { "userId": input_ref("assignee_id") } },
            { "id": "check_priority", "node_type": "field.isEmpty", "params": { "field": "inputs.priority" } },
            { "id": "branch_priority", "node_type": "flow.branch", "params": { "condition": "check_priority" } },
            { "id": "set_priority", "node_type": "ticket.setPriority", "params": { "priority": input_ref("priority") } },
            { "id": "check_tag", "node_type": "field.isEmpty", "params": { "field": "inputs.tag" } },
            { "id": "branch_tag", "node_type": "flow.branch", "params": { "condition": "check_tag" } },
            { "id": "set_tag", "node_type": "ticket.setTags", "params": { "tags": [input_ref("tag")] } },
            { "id": "check_notify_user", "node_type": "field.isEmpty", "params": { "field": "inputs.notify_user_id" } },
            { "id": "branch_notify_user", "node_type": "flow.branch", "params": { "condition": "check_notify_user" } },
            {
                "id": "notify_ticket",
                "node_type": "notification.send",
                "params": {
                    "userIds": [input_ref("notify_user_id")],
                    "kind": "ticket_update",
                    "title": input_ref("notify_title"),
                    "body": input_ref("notify_body")
                }
            },
            { "id": "check_email", "node_type": "field.isEmpty", "params": { "field": "inputs.notify_email" } },
            { "id": "branch_email", "node_type": "flow.branch", "params": { "condition": "check_email" } },
            {
                "id": "send_email",
                "node_type": "email.send",
                "params": {
                    "to": input_ref("notify_email"),
                    "subject": input_ref("email_subject"),
                    "body": input_ref("email_body")
                }
            },
            { "id": "add_note", "node_type": "ticket.internalNote", "params": { "body": input_ref("internal_note") } },
            { "id": "add_checklist", "node_type": "ticket.addChecklistItem", "params": { "text": input_ref("checklist_item") } },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ],
        "edges": [
            { "from": "check_assignee", "to": "branch_assignee" },
            { "from": "branch_assignee", "to": "check_priority", "label": "true" },
            { "from": "branch_assignee", "to": "assign_ticket", "label": "false" },
            { "from": "assign_ticket", "to": "check_priority" },
            { "from": "check_priority", "to": "branch_priority" },
            { "from": "branch_priority", "to": "check_tag", "label": "true" },
            { "from": "branch_priority", "to": "set_priority", "label": "false" },
            { "from": "set_priority", "to": "check_tag" },
            { "from": "check_tag", "to": "branch_tag" },
            { "from": "branch_tag", "to": "check_notify_user", "label": "true" },
            { "from": "branch_tag", "to": "set_tag", "label": "false" },
            { "from": "set_tag", "to": "check_notify_user" },
            { "from": "check_notify_user", "to": "branch_notify_user" },
            { "from": "branch_notify_user", "to": "check_email", "label": "true" },
            { "from": "branch_notify_user", "to": "notify_ticket", "label": "false" },
            { "from": "notify_ticket", "to": "check_email" },
            { "from": "check_email", "to": "branch_email" },
            { "from": "branch_email", "to": "add_note", "label": "true" },
            { "from": "branch_email", "to": "send_email", "label": "false" },
            { "from": "send_email", "to": "add_note" },
            { "from": "add_note", "to": "add_checklist" },
            { "from": "add_checklist", "to": "stop" }
        ]
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: TICKET_ARRIVAL_TRIAGE_KEY.into(),
        version: 1,
        name: "Ticket arrival triage".into(),
        description: "Example routing on ticket arrival: add an internal note and checklist item every time, and optionally assign, prioritise, tag, notify or email using the workflow inputs. Clone it per board and set the trigger filter to scope it.".into(),
        category: "tickets".into(),
        tags: vec!["default".into(), "ticket".into(), "triage".into(), "arrival".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Optionally assign, prioritise and tag the arriving ticket".into(),
            "Optionally notify a user or email a recipient".into(),
            "Add an internal note and a checklist item, then stop".into(),
        ],
        version_notes: "Initial default ticket arrival triage workflow.".into(),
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
    fn arrival_triage_is_safe_by_default_and_covers_the_actions() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, TICKET_ARRIVAL_TRIAGE_KEY);
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.created"));
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        assert!(!doc.uses_ai());
        for required in [
            "ticket.assign",
            "ticket.setPriority",
            "ticket.setTags",
            "notification.send",
            "email.send",
            "ticket.internalNote",
            "ticket.addChecklistItem",
        ] {
            assert!(doc.nodes.iter().any(|n| n.node_type == required), "missing {required}");
        }
        // Every optional action is gated on an empty check so defaults are safe.
        for input in ["assignee_id", "priority", "tag", "notify_user_id", "notify_email"] {
            assert!(
                doc.inputs.iter().any(|d| d.key == input && d.default.is_none()),
                "{input} must have no default"
            );
        }
    }
}
