use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::json;

pub fn template() -> WorkflowTemplate {
    WorkflowTemplate {
        key: "starter-urgent-ticket".into(),
        version: 1,
        name: "Flag urgent tickets".into(),
        description: "When a new ticket arrives at P1, raise its priority and leave an internal note for the team.".into(),
        category: "tickets".into(),
        tags: vec!["starter".into(), "triage".into(), "ticket".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: vec![],
        steps: vec![
            "Continue only when the ticket priority is already P1".into(),
            "Add an internal note explaining the automatic escalation".into(),
        ],
        version_notes: "Initial starter workflow".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 1,
            "execution_mode": "deterministic",
            "nodes": [
                { "id": "priority", "node_type": "field.equals", "params": { "field": "ticket.priority", "value": "p1" } },
                { "id": "is_p1", "node_type": "flow.branch", "params": { "condition": "priority" } },
                { "id": "raise", "node_type": "ticket.setPriority", "params": { "priority": "p1" } },
                { "id": "note", "node_type": "ticket.internalNote", "params": { "body": "Escalated automatically: a critical ticket arrived." } },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "priority", "to": "is_p1" },
                { "from": "is_p1", "to": "raise", "label": "true" },
                { "from": "is_p1", "to": "stop", "label": "false" },
                { "from": "raise", "to": "note" },
                { "from": "note", "to": "stop" }
            ]
        }),
    }
}
