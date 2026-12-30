use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::json;

pub fn template() -> WorkflowTemplate {
    WorkflowTemplate {
        key: "example-data-template-notification".into(),
        version: 1,
        name: "Notify the team with a data template".into(),
        description: "Composes a message using a data template and sends it as an in-product notification. Replace the placeholder recipient with a real user or role before enabling.".into(),
        category: "people".into(),
        tags: vec!["example".into(), "notification".into(), "data-template".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: vec![],
        steps: vec![
            "Compose the notification body from a data template".into(),
            "Send the notification to the team".into(),
            "End the run".into(),
        ],
        version_notes: "Initial people/data-template example".into(),
        install_by_default: false,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 1,
            "execution_mode": "deterministic",
            "nodes": [
                {
                    "id": "message",
                    "node_type": "value.template",
                    "params": {
                        "template": "Hello {client.name}, we have received your ticket {ticket.number} and will follow up shortly.",
                        "fields": { "client.name": "there", "ticket.number": "request" }
                    }
                },
                {
                    "id": "send",
                    "node_type": "notification.send",
                    "params": {
                        "userIds": ["00000000-0000-0000-0000-000000000001"],
                        "kind": "ticket_update",
                        "title": "We received a new ticket",
                        "body": { "$ref": { "node": "message", "path": "text" } }
                    }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "message", "to": "send" },
                { "from": "send", "to": "stop" }
            ]
        }),
    }
}
