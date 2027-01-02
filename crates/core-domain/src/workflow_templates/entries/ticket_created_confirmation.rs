//! Default ticket received confirmation (issue #559).
//!
//! Replaces the hard-coded inbound-email autoresponder with a seeded,
//! editable workflow. Only inbound-email tickets match (`event.source`), the
//! threading and outbound ledger mechanics stay in the code-backed
//! `ticket.sendConfirmation` node, and disabling the workflow turns the
//! confirmation off with no hidden fallback.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, TICKET_CONFIRMATION_KEY};
use serde_json::{json, Value};

fn document() -> Value {
    json!({
        "version": "1",
        "loop_max_depth": 1,
        "execution_mode": "deterministic",
        "subject_kinds": ["ticket"],
        "duplicate_policy": "refuse_active",
        "inputs": [
            {
                "key": "subject_template",
                "label": "Confirmation subject",
                "type": "text",
                "required": false,
                "default": "[{{ticket.number}}] {{ticket.summary}} — we received your request",
                "description": "Subject line for the confirmation. Uses the closed email template variables ({{ticket.number}}, {{ticket.summary}})."
            },
            {
                "key": "body_template",
                "label": "Confirmation body",
                "type": "long_text",
                "required": false,
                "default": "Your request \"{{ticket.summary}}\" was received and registered as ticket {{ticket.number}}.\nReply to this email to add information — keep the [{{ticket.number}}] tag in the subject.",
                "description": "Plain-text body for the confirmation. Uses the closed email template variables."
            },
            {
                "key": "html_template",
                "label": "Confirmation HTML body",
                "type": "long_text",
                "required": false,
                "default": "",
                "description": "Optional HTML body for the confirmation. Leave empty for a text-only message."
            }
        ],
        "nodes": [
            {
                "id": "is_inbound_email",
                "node_type": "field.equals",
                "params": { "field": "event.source", "value": "inbound_email" }
            },
            {
                "id": "branch_email",
                "node_type": "flow.branch",
                "params": { "condition": "is_inbound_email" }
            },
            {
                "id": "send_confirmation",
                "node_type": "ticket.sendConfirmation",
                "params": {
                    "subject": { "$ref": { "from": "inputs", "path": "subject_template" } },
                    "body": { "$ref": { "from": "inputs", "path": "body_template" } },
                    "html": { "$ref": { "from": "inputs", "path": "html_template" } }
                }
            },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ],
        "edges": [
            { "from": "is_inbound_email", "to": "branch_email" },
            { "from": "branch_email", "to": "send_confirmation", "label": "true" },
            { "from": "branch_email", "to": "stop", "label": "false" },
            { "from": "send_confirmation", "to": "stop" }
        ]
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: TICKET_CONFIRMATION_KEY.into(),
        version: 1,
        name: "Ticket received confirmation".into(),
        description: "Acknowledges an inbound-email ticket with an editable subject and body, threaded to the original message. Disable the workflow to stop confirmations with no hidden fallback.".into(),
        category: "tickets".into(),
        tags: vec!["default".into(), "ticket".into(), "email".into(), "confirmation".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Continue only when the ticket was created from an inbound email".into(),
            "Send the editable confirmation copy, threaded to the inbound message through the outbound ledger".into(),
        ],
        version_notes: "Initial default ticket received confirmation workflow.".into(),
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
    fn ticket_confirmation_is_deterministic_and_email_scoped() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, TICKET_CONFIRMATION_KEY);
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.created"));
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        assert!(!doc.uses_ai());
        let node = doc.node("send_confirmation").expect("confirmation node");
        assert_eq!(node.node_type, "ticket.sendConfirmation");
        let condition = doc.node("is_inbound_email").expect("source condition");
        assert_eq!(condition.params["field"], "event.source");
        assert_eq!(condition.params["value"], "inbound_email");
    }
}
