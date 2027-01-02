//! Default ticket board-move side-effect example (issue #559).
//!
//! Board moves keep the SLA/status-remapping invariants in the service; this
//! editable follow-up leaves a note and optionally notifies a user.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, TICKET_BOARD_MOVE_FOLLOWUPS_KEY};
use serde_json::{json, Value};

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn document() -> Value {
    let inputs = json!([
        {
            "key": "move_note",
            "label": "Internal note",
            "type": "long_text",
            "required": false,
            "default": "Ticket moved to another board. Review the new board's queue and SLA ownership.",
            "description": "Internal note added when a ticket changes boards."
        },
        {
            "key": "notify_user_id",
            "label": "Notify user",
            "type": "user",
            "required": false,
            "description": "Optional staff user to notify in-app when the ticket changes boards."
        },
        {
            "key": "notify_title",
            "label": "Notification title",
            "type": "text",
            "required": false,
            "default": "Ticket moved to another board",
            "description": "Title of the optional notification."
        },
        {
            "key": "notify_body",
            "label": "Notification body",
            "type": "long_text",
            "required": false,
            "default": "A ticket moved to another board.",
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
            { "id": "check_notify_user", "node_type": "field.isEmpty", "params": { "field": "inputs.notify_user_id" } },
            { "id": "branch_notify_user", "node_type": "flow.branch", "params": { "condition": "check_notify_user" } },
            {
                "id": "notify_moved",
                "node_type": "notification.send",
                "params": {
                    "userIds": [input_ref("notify_user_id")],
                    "kind": "ticket_update",
                    "title": input_ref("notify_title"),
                    "body": input_ref("notify_body")
                }
            },
            { "id": "add_note", "node_type": "ticket.internalNote", "params": { "body": input_ref("move_note") } },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ],
        "edges": [
            { "from": "check_notify_user", "to": "branch_notify_user" },
            { "from": "branch_notify_user", "to": "add_note", "label": "true" },
            { "from": "branch_notify_user", "to": "notify_moved", "label": "false" },
            { "from": "notify_moved", "to": "add_note" },
            { "from": "add_note", "to": "stop" }
        ]
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: TICKET_BOARD_MOVE_FOLLOWUPS_KEY.into(),
        version: 1,
        name: "Ticket board-move follow-ups".into(),
        description: "Example board-moved side effects: leave an internal note and optionally notify a user. The move's status remap, SLA handling and permissions stay in core.".into(),
        category: "tickets".into(),
        tags: vec!["default".into(), "ticket".into(), "board".into(), "follow-up".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.board_moved".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Optionally notify a user about the move".into(),
            "Add an internal note to the moved ticket, then stop".into(),
        ],
        version_notes: "Initial default board-move follow-up example.".into(),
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
    fn board_move_followup_is_deterministic_and_optional_notify() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, TICKET_BOARD_MOVE_FOLLOWUPS_KEY);
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.board_moved"));
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        assert!(!doc.uses_ai());
        assert!(doc.nodes.iter().any(|n| n.node_type == "ticket.internalNote"));
        assert!(doc.nodes.iter().any(|n| n.node_type == "notification.send"));
    }
}
