//! Default post-close follow-up example (issue #559).
//!
//! Optional branches are off by default: a seeded workflow does not open a
//! human task or notify anyone until an admin turns a branch on. The close
//! gates, checklist requirements and reopen semantics stay in the ticket
//! service and are never bypassed by this workflow.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, TICKET_CLOSED_FOLLOWUPS_KEY};
use serde_json::{json, Value};

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn document() -> Value {
    let inputs = json!([
        {
            "key": "create_review_task",
            "label": "Create review task",
            "type": "boolean",
            "required": false,
            "default": false,
            "description": "When true, creates one human review task after a ticket closes. Off by default."
        },
        {
            "key": "review_title",
            "label": "Review task title",
            "type": "text",
            "required": false,
            "default": "Review closed ticket",
            "description": "Title of the optional review task."
        },
        {
            "key": "review_instructions",
            "label": "Review task instructions",
            "type": "long_text",
            "required": false,
            "default": "Review the resolution and reopen the ticket if the client reports the issue is not resolved.",
            "description": "Instructions shown to whoever picks up the review task."
        },
        {
            "key": "notify_user_id",
            "label": "Notify user",
            "type": "user",
            "required": false,
            "description": "Optional staff user to notify after the ticket closes."
        },
        {
            "key": "notify_title",
            "label": "Notification title",
            "type": "text",
            "required": false,
            "default": "Ticket closed",
            "description": "Title of the optional notification."
        },
        {
            "key": "notify_body",
            "label": "Notification body",
            "type": "long_text",
            "required": false,
            "default": "A ticket was closed. Review the resolution and watch for a client reply.",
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
            { "id": "review_enabled", "node_type": "field.equals", "params": { "field": "inputs.create_review_task", "value": true } },
            { "id": "branch_review", "node_type": "flow.branch", "params": { "condition": "review_enabled" } },
            {
                "id": "review_task",
                "node_type": "human.task",
                "params": {
                    "title": input_ref("review_title"),
                    "instructions": input_ref("review_instructions"),
                    "assignee": { "kind": "any" },
                    "expiresIn": "72h",
                    "onExpiry": "fail"
                }
            },
            { "id": "check_notify_user", "node_type": "field.isEmpty", "params": { "field": "inputs.notify_user_id" } },
            { "id": "branch_notify_user", "node_type": "flow.branch", "params": { "condition": "check_notify_user" } },
            {
                "id": "notify_closed",
                "node_type": "notification.send",
                "params": {
                    "userIds": [input_ref("notify_user_id")],
                    "kind": "ticket_update",
                    "title": input_ref("notify_title"),
                    "body": input_ref("notify_body")
                }
            },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ],
        "edges": [
            { "from": "review_enabled", "to": "branch_review" },
            { "from": "branch_review", "to": "review_task", "label": "true" },
            { "from": "branch_review", "to": "check_notify_user", "label": "false" },
            { "from": "review_task", "to": "check_notify_user" },
            { "from": "check_notify_user", "to": "branch_notify_user" },
            { "from": "branch_notify_user", "to": "stop", "label": "true" },
            { "from": "branch_notify_user", "to": "notify_closed", "label": "false" },
            { "from": "notify_closed", "to": "stop" }
        ]
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: TICKET_CLOSED_FOLLOWUPS_KEY.into(),
        version: 1,
        name: "Post-close follow-ups".into(),
        description: "Optional post-close work: create a human review task and/or notify a user. Both branches are off by default and the ticket's close gates and reopen rules stay in core.".into(),
        category: "tickets".into(),
        tags: vec!["default".into(), "ticket".into(), "close".into(), "follow-up".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.closed".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Optionally create a human review task for the closed ticket".into(),
            "Optionally notify a user about the close".into(),
        ],
        version_notes: "Initial default post-close follow-up example.".into(),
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
    fn closed_followups_have_safe_off_by_default_branches() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, TICKET_CLOSED_FOLLOWUPS_KEY);
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.closed"));
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        assert!(!doc.uses_ai());
        let review = doc
            .inputs
            .iter()
            .find(|i| i.key == "create_review_task")
            .expect("review input");
        assert_eq!(review.default, Some(json!(false)));
        let notify = doc
            .inputs
            .iter()
            .find(|i| i.key == "notify_user_id")
            .expect("notify input");
        assert_eq!(notify.default, None);
        assert!(doc.nodes.iter().any(|n| n.node_type == "human.task"));
        assert!(doc.nodes.iter().any(|n| n.node_type == "notification.send"));
    }
}
