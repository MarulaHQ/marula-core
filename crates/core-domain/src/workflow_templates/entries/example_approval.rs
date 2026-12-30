use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::json;

pub fn template() -> WorkflowTemplate {
    WorkflowTemplate {
        key: "example-human-approval".into(),
        version: 1,
        name: "Human review before closing".into(),
        description: "Parks the run for a person to review the ticket and record their decision before the workflow ends.".into(),
        category: "people".into(),
        tags: vec!["example".into(), "human-task".into(), "approval".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: vec![],
        steps: vec!["Create a human task for any eligible team member".into(), "End the run when the task is completed".into()],
        version_notes: "Initial example".into(),
        install_by_default: false,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 1,
            "execution_mode": "deterministic",
            "nodes": [
                {
                    "id": "review",
                    "node_type": "human.task",
                    "params": {
                        "title": "Review new ticket",
                        "instructions": "Check the ticket details and record the outcome.",
                        "assignee": { "kind": "any" },
                        "expiresIn": "24h",
                        "onExpiry": "continue"
                    }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [{ "from": "review", "to": "stop" }]
        }),
    }
}
