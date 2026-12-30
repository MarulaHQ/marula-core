//! Human authoring metadata for the node catalogue (issue #539).
//!
//! The registry's `agent_description` is written for an LLM; a person in the
//! canvas needs a shorter summary, a "when not to use", field labels and
//! examples, output meaning, repeat safety, setup and AI notes. This module
//! is the single source for that help so the palette, inspector, validation,
//! AI authoring prompt, skill pack, MCP resources and docs cannot drift.
//!
//! Completeness is mechanical: every executable node gets help (derived from
//! its declaration plus curated overrides), and every declared input
//! property gets a field entry. The test below enforces both.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::node_registry::{self, NodeFamily, NodeType};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldHelp {
    pub key: String,
    pub label: String,
    pub help: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeHelp {
    /// Plain-language one-sentence summary.
    pub summary: String,
    /// Longer guidance for the inspector and hover card.
    pub when_to_use: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when_not_to_use: Option<String>,
    pub category: String,
    pub keywords: Vec<String>,
    pub docs_anchor: String,
    pub fields: Vec<FieldHelp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_hint: Option<String>,
    pub repeat_safety: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_note: Option<String>,
}

/// Curated metadata for the nodes people reach for first. Every other node
/// still gets complete derived help below, so the catalogue is never missing
/// a description or field entry.
struct Override {
    id: &'static str,
    summary: &'static str,
    when_not: Option<&'static str>,
    category: Option<&'static str>,
    setup: &'static [&'static str],
    ai_note: Option<&'static str>,
}

const OVERRIDES: &[Override] = &[
    Override { id: "email.send", summary: "Send an email through the organisation's configured email transport.", when_not: Some("Do not use to notify internal staff when an in-product notification is enough."), category: Some("people"), setup: &["email_transport"], ai_note: None },
    Override { id: "notification.send", summary: "Send an in-product notification to one or more staff users, honouring their preferences and quiet hours.", when_not: Some("Do not use for external clients; use email.send, sms.send or portal.notify."), category: Some("people"), setup: &[], ai_note: None },
    Override { id: "sms.send", summary: "Send an SMS through the organisation's SMS provider; skips with a typed reason when no provider is configured.", when_not: Some("Do not use for long messages; keep the body under 1600 characters and prefer email for detail."), category: Some("people"), setup: &["sms_provider"], ai_note: None },
    Override { id: "portal.notify", summary: "Notify a client's portal user through the portal channel.", when_not: Some("Do not use for staff members; staff use notification.send."), category: Some("people"), setup: &["portal"], ai_note: None },
    Override { id: "human.task", summary: "Pause the run and assign a person real work with instructions, due date, fields and evidence.", when_not: Some("Use flow.awaitApproval when the only decision is approve or decline."), category: Some("people"), setup: &[], ai_note: None },
    Override { id: "flow.awaitApproval", summary: "Pause the run for named approvers to approve or decline a proposal before continuing.", when_not: Some("Use human.task when the person must do work and record evidence, not just decide yes/no."), category: Some("flow"), setup: &[], ai_note: None },
    Override { id: "flow.delay", summary: "Park the run for a duration such as 4h or 2d, then continue without holding a worker.", when_not: Some("Do not use to wait for a specific event; use flow.waitFor or flow.deadline."), category: Some("flow"), setup: &[], ai_note: None },
    Override { id: "flow.branch", summary: "Split the run into true and false paths based on a condition's answer.", when_not: Some("Use flow.switch for several cases on one value instead of chaining branches."), category: Some("flow"), setup: &[], ai_note: None },
    Override { id: "value.template", summary: "Compose readable text from {named} fields, such as a message body using a client or ticket value.", when_not: Some("Do not use for logic or expressions; templates substitute plain text fields only."), category: Some("data"), setup: &[], ai_note: None },
    Override { id: "value.reference", summary: "Point at a field of an upstream step's output with a validated typed reference.", when_not: Some("Do not use as an expression string; references are typed data paths."), category: Some("data"), setup: &[], ai_note: None },
    Override { id: "ai.completion", summary: "Ask a granted AI completion surface to draft or summarise free text from a prompt and context.", when_not: Some("Do not let free text drive an irreversible action without a human task or decision gate."), category: Some("ai"), setup: &["ai_completion_surface"], ai_note: Some("AI-augmented runtime step. It runs only where the org enables AI and grants the surface; it may refuse with a typed availability result.") },
    Override { id: "decision.ask", summary: "Ask one configured decision surface a small set of atomic questions and get structured, addressable answers.", when_not: Some("Do not use as a general chat completion; use ai.completion for free text."), category: Some("ai"), setup: &["ai_decision_surface"], ai_note: Some("AI-augmented runtime step. It costs money per call and is not idempotent; the decision surface must be enabled and granted.") },
    Override { id: "ticket.setPriority", summary: "Set a ticket's priority to P1–P4. Safe to repeat.", when_not: None, category: Some("tickets"), setup: &[], ai_note: None },
    Override { id: "ticket.internalNote", summary: "Add an internal note that is never visible to the client.", when_not: Some("Use ticket.comment when the client should see the message."), category: Some("tickets"), setup: &[], ai_note: None },
    Override { id: "flow.stop", summary: "End the run successfully.", when_not: None, category: Some("flow"), setup: &[], ai_note: None },
];

fn override_for(id: &str) -> Option<&'static Override> {
    OVERRIDES.iter().find(|o| o.id == id)
}

fn humanize(key: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for ch in key.chars() {
        if ch == '_' || ch == '-' {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(if out.is_empty() {
            ch.to_ascii_uppercase()
        } else {
            ch
        });
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
    }
    // Capitalise the first letter of every word for short labels.
    out.split(' ')
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn field_help(key: &str, schema: &Value) -> FieldHelp {
    let description = schema
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let known = match key {
        "to" => Some(("Recipient", "Email address, phone number or portal user target that receives this message.")),
        "body" => Some(("Message", "The text the recipient reads. Use a value.template step and a reference when the message includes Marula data.")),
        "subject" => Some(("Subject", "Short subject line shown to the recipient.")),
        "title" => Some(("Title", "Short headline naming this step or task.")),
        "instructions" => Some(("Instructions", "Tell the person exactly what to do and what evidence to record.")),
        "assignee" => Some(("Assignee", "Who is responsible: a named user, a role, the subject owner, the starter or any eligible member.")),
        "expiresIn" => Some(("Expires after", "How long the task or wait may stay open before the expiry rule applies, e.g. 24h.")),
        "template" => Some(("Template", "Text with {named} placeholders. Insert a field token with the token picker; no expressions or code.")),
        "fields" => Some(("Template fields", "Values substituted into the named placeholders. Add a reference from an upstream step for Marula data.")),
        "condition" => Some(("Condition", "The condition step whose answer chooses the path.")),
        "duration" => Some(("Duration", "How long to wait, e.g. 30m, 4h or 2d.")),
        "priority" => Some(("Priority", "Ticket priority: p1 (urgent) through p4 (low).")),
        "userIds" => Some(("Recipients", "Staff users who receive the in-product notification.")),
        "kind" => Some(("Kind", "Notification category that drives preferences and display.")),
        "ticketId" => Some(("Ticket", "Ticket to act on. Omit it to use the ticket that triggered the run.")),
        "prompt" => Some(("Prompt", "Question or context sent to the model. This is AI-assisted; review output before acting on it.")),
        _ => None,
    };
    let label = match known {
        Some((label, _)) => label.to_string(),
        None => humanize(key),
    };
    let help = known
        .map(|(_, h)| h.to_string())
        .or(description)
        .unwrap_or_else(|| format!("Value for the {} setting.", humanize(key).to_lowercase()));
    let format = schema.get("format").and_then(Value::as_str);
    let ty = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("string");
    let example = if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        values.first().cloned()
    } else if ty == "boolean" {
        Some(Value::Bool(true))
    } else if ty == "integer" || ty == "number" {
        Some(Value::from(1))
    } else if ty == "array" {
        Some(Value::Array(vec![]))
    } else if ty == "object" {
        Some(Value::Object(Default::default()))
    } else if format == Some("uuid") {
        Some(Value::String("00000000-0000-0000-0000-000000000001".into()))
    } else {
        None
    };
    let placeholder = match (key, format) {
        ("ticketId", _) | (_, Some("uuid")) => Some("Choose a record in this organisation".into()),
        ("duration", _) | ("expiresIn", _) => Some("e.g. 24h".into()),
        ("to", _) => Some("name@example.com".into()),
        _ => None,
    };
    FieldHelp {
        key: key.to_string(),
        label,
        help,
        placeholder,
        example,
    }
}

fn fields_from_schema(node: &NodeType) -> Vec<FieldHelp> {
    let schema = node_registry::input_schema(node.id).unwrap_or(Value::Null);
    let mut out = Vec::new();
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (key, prop) in props {
            out.push(field_help(key, prop));
        }
    }
    out
}

fn output_hint(node: &NodeType) -> Option<String> {
    if node.id == "human.task" {
        return Some(
            "Outputs the taskId, status/outcome and the completed person's note, fields and files."
                .into(),
        );
    }
    if node.id == "value.template" {
        return Some("Outputs text: the rendered string other steps can reference.".into());
    }
    if node.id == "value.reference" {
        return Some("Outputs value: the referenced upstream field.".into());
    }
    let schema = node_registry::output_schema(node.id)?;
    let props = schema.get("properties").and_then(Value::as_object)?;
    if props.is_empty() {
        return None;
    }
    Some(format!(
        "Outputs: {}.",
        props
            .keys()
            .map(|k| humanize(k))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn category_for(node: &NodeType, ov: Option<&Override>) -> String {
    if let Some(cat) = ov.and_then(|o| o.category) {
        return cat.to_string();
    }
    match node.family {
        NodeFamily::Trigger => "trigger",
        NodeFamily::Action => "actions",
        NodeFamily::Control => "flow",
        NodeFamily::Condition => "conditions",
        NodeFamily::Decision => "ai",
        NodeFamily::Value => "data",
    }
    .to_string()
}

/// Complete human metadata for one node declaration.
pub fn help_for(node: &NodeType) -> NodeHelp {
    let ov = override_for(node.id);
    let summary = ov.map(|o| o.summary.to_string()).unwrap_or_else(|| {
        node.agent_description
            .split(". ")
            .next()
            .unwrap_or(node.agent_description)
            .trim_end_matches('.')
            .to_string()
            + "."
    });
    let category = category_for(node, ov);
    let mut keywords = vec![
        node.id.to_string(),
        node.label.to_string(),
        node.family.as_str().to_string(),
        category.clone(),
    ];
    for word in node.agent_description.split_whitespace().take(40) {
        let cleaned = word
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();
        if cleaned.len() >= 4 && !keywords.contains(&cleaned) {
            keywords.push(cleaned);
        }
    }
    keywords.sort();
    keywords.dedup();
    NodeHelp {
        summary,
        when_to_use: node.agent_description.to_string(),
        when_not_to_use: ov.and_then(|o| o.when_not.map(str::to_string)),
        category,
        keywords,
        docs_anchor: format!("workflow-node-catalogue-{}", node.id.replace('.', "-")),
        fields: fields_from_schema(node),
        output_hint: output_hint(node),
        repeat_safety: if node.idempotent {
            "Safe to repeat: running this step twice leaves the same result.".into()
        } else {
            "Not safe to repeat: a second run repeats the effect (or spends money again).".into()
        },
        setup: ov
            .map(|o| o.setup.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default(),
        ai_note: ov.and_then(|o| o.ai_note.map(str::to_string)),
    }
}

/// Every executable node's help, for the API / AI tools / documentation.
pub fn all_help() -> Vec<(String, NodeHelp)> {
    node_registry::all()
        .iter()
        .filter(|n| n.executable)
        .map(|n| (n.id.to_string(), help_for(n)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_executable_node_has_complete_human_metadata() {
        for node in node_registry::all().iter().filter(|n| n.executable) {
            let help = help_for(node);
            assert!(!help.summary.trim().is_empty(), "{} summary", node.id);
            assert!(
                !help.when_to_use.trim().is_empty(),
                "{} when_to_use",
                node.id
            );
            assert!(!help.category.trim().is_empty(), "{} category", node.id);
            assert!(!help.repeat_safety.trim().is_empty(), "{} repeat", node.id);
            assert!(help.docs_anchor.starts_with("workflow-node-catalogue-"));
            let schema = node_registry::input_schema(node.id).unwrap_or(Value::Null);
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for key in props.keys() {
                    let field = help
                        .fields
                        .iter()
                        .find(|f| &f.key == key)
                        .unwrap_or_else(|| panic!("{} missing field help for {key}", node.id));
                    assert!(!field.label.trim().is_empty(), "{} {key} label", node.id);
                    assert!(!field.help.trim().is_empty(), "{} {key} help", node.id);
                }
            }
        }
    }

    #[test]
    fn key_people_and_data_nodes_carry_curated_setup_and_ai_notes() {
        let email = node_registry::require("email.send").expect("email node");
        let help = help_for(email);
        assert_eq!(help.category, "people");
        assert!(help.setup.contains(&"email_transport".to_string()));
        let ai = help_for(node_registry::require("ai.completion").expect("ai node"));
        assert!(ai.ai_note.is_some());
        assert!(ai.setup.contains(&"ai_completion_surface".to_string()));
    }
}
