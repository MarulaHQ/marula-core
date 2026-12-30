use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::json;

pub fn template() -> WorkflowTemplate {
    WorkflowTemplate {
        key: "example-ai-ticket-triage".into(),
        version: 1,
        name: "AI-assisted ticket triage".into(),
        description: "Asks the ticket-triage decision surface for a classification, then a person confirms the outcome. Works with AI off by using the deterministic starter workflow.".into(),
        category: "ai".into(),
        tags: vec!["example".into(), "ai".into(), "triage".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "ai_augmented".into(),
        ai_requirements: vec!["decision_ticket_triage".into()],
        deterministic_fallback: Some("starter-urgent-ticket".into()),
        required_setup: vec!["ai_decision_surface".into()],
        inputs: vec![],
        steps: vec![
            "Ask the ticket triage decision surface".into(),
            "Create a human task for a person to review the answer".into(),
            "End the run when the task is completed".into(),
        ],
        version_notes: "Initial AI-augmented example".into(),
        install_by_default: false,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 1,
            "execution_mode": "ai_augmented",
            "nodes": [
                {
                    "id": "triage",
                    "node_type": "decision.ask",
                    "params": {
                        "surface": "decision_ticket_triage",
                        "questionSet": { "source": "surface_config" },
                        "subject": { "entityType": "ticket" }
                    }
                },
                {
                    "id": "review",
                    "node_type": "human.task",
                    "params": {
                        "title": "Review AI triage suggestion",
                        "instructions": "Check the suggested classification and adjust the ticket if needed.",
                        "assignee": { "kind": "any" },
                        "expiresIn": "24h",
                        "onExpiry": "continue"
                    }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "triage", "to": "review" },
                { "from": "review", "to": "stop" }
            ]
        }),
    }
}
