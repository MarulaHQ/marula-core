//! Default CSAT survey on ticket close (issue #559).
//!
//! Replaces the dedicated worker consumer's `ticket.closed` policy path. The
//! workflow's enabled state is the "send on resolve" switch; the node params
//! mirror the remaining `csat.*` settings so an org edits one document. The
//! survey queue, single-use token, quiet-hours deferral and rendering stay in
//! the code-backed `csat.request` node and the outbound ledger.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, TICKET_CLOSED_CSAT_KEY};
use serde_json::{json, Value};

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn document() -> Value {
    let inputs = json!([
        {
            "key": "min_interval_hours",
            "label": "Minimum interval per client (hours)",
            "type": "number",
            "required": false,
            "default": 168,
            "description": "Skip the survey when this client received one within this many hours; 0 disables the per-client interval."
        },
        {
            "key": "token_ttl_days",
            "label": "Response link validity (days)",
            "type": "number",
            "required": false,
            "default": 14,
            "description": "How many days the single-use response link stays valid."
        },
        {
            "key": "quiet_from",
            "label": "Quiet hours start (HH:MM)",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Local HH:MM in the org timezone surveys defer to; empty means no quiet window."
        },
        {
            "key": "quiet_until",
            "label": "Quiet hours end (HH:MM)",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Local HH:MM in the org timezone surveys defer to; empty means no quiet window."
        },
        {
            "key": "delay",
            "label": "Delay before sending",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Optional delay such as 24h or 30m before the survey becomes due; empty sends immediately after quiet-hours deferral."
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
            {
                "id": "request_survey",
                "node_type": "csat.request",
                "params": {
                    "minIntervalHours": input_ref("min_interval_hours"),
                    "tokenTtlDays": input_ref("token_ttl_days"),
                    "quietFrom": input_ref("quiet_from"),
                    "quietUntil": input_ref("quiet_until"),
                    "delay": input_ref("delay")
                }
            },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ],
        "edges": [{ "from": "request_survey", "to": "stop" }]
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: TICKET_CLOSED_CSAT_KEY.into(),
        version: 1,
        name: "CSAT survey on close".into(),
        description: "Sends the single-use satisfaction survey when a ticket closes. Enabling or disabling this workflow is the send-on-resolve switch; the interval, link validity, quiet hours and delay are editable parameters. Works with AI off.".into(),
        category: "tickets".into(),
        tags: vec!["default".into(), "ticket".into(), "csat".into(), "survey".into(), "close".into()],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.closed".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "When a ticket closes, apply the per-client minimum interval and quiet-hours policy".into(),
            "Queue and deliver the single-use survey link through the outbound mail ledger".into(),
        ],
        version_notes: "Initial default CSAT survey on close workflow.".into(),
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
    fn csat_template_mirrors_the_settings_and_is_deterministic() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, TICKET_CLOSED_CSAT_KEY);
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.closed"));
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        assert!(!doc.uses_ai());
        let node = doc.node("request_survey").expect("survey node");
        assert_eq!(node.node_type, "csat.request");
        let defaults: std::collections::BTreeMap<&str, Value> = doc
            .inputs
            .iter()
            .map(|i| (i.key.as_str(), i.default.clone().unwrap_or(Value::Null)))
            .collect();
        assert_eq!(defaults["min_interval_hours"], json!(168));
        assert_eq!(defaults["token_ttl_days"], json!(14));
        assert_eq!(defaults["quiet_from"], json!(""));
        assert_eq!(defaults["quiet_until"], json!(""));
        assert_eq!(defaults["delay"], json!(""));
    }
}
