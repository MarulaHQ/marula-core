use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::json;

pub fn template() -> WorkflowTemplate {
    WorkflowTemplate {
        key: "example-scheduled-check".into(),
        version: 1,
        name: "Scheduled weekly check".into(),
        description: "Runs on a schedule and gives a team member a weekly check task with a checklist.".into(),
        category: "operations".into(),
        tags: vec!["example".into(), "schedule".into(), "checklist".into()],
        subject_kind: AutomationSubjectKind::Organization,
        trigger_kind: "schedule".into(),
        trigger_event: Some("trigger.schedule".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: vec![],
        steps: vec!["Create a scheduled human task".into(), "End the run when it is completed".into()],
        version_notes: "Initial example".into(),
        install_by_default: false,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 1,
            "execution_mode": "deterministic",
            "nodes": [
                {
                    "id": "check",
                    "node_type": "human.task",
                    "params": {
                        "title": "Complete the weekly check",
                        "instructions": "Work through the checklist and record the result.",
                        "assignee": { "kind": "any" },
                        "expiresIn": "48h",
                        "onExpiry": "continue",
                        "checklist": ["Confirm backups ran", "Review open alerts"]
                    }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [{ "from": "check", "to": "stop" }]
        }),
    }
}
