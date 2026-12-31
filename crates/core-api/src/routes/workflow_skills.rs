//! Product-owned workflow authoring skill pack (issue #539).
//!
//! This is code-owned guidance for the in-product Build-with-AI loop and for
//! connected agents through MCP/docs. It is NOT org-uploaded Agent Skills
//! data: those are untrusted prompt snippets managed by the org, while this
//! pack ships with the release and is versioned against the node/template
//! catalogue.
//!
//! Progressive disclosure: the authoring prompt includes the short overview;
//! the model fetches a topic on demand with `get_skill_topic`.

use serde_json::{json, Value};

use core_domain::node_registry;
use core_domain::workflow_templates;

pub const SKILL_VERSION: &str = "1";

pub struct SkillTopic {
    pub id: &'static str,
    pub title: &'static str,
    pub body: &'static str,
}

pub const TOPICS: &[SkillTopic] = &[
    SkillTopic {
        id: "overview",
        title: "How Marula workflows work",
        body: "A workflow is a validated WorkflowDocument: nodes (typed catalogue steps) and edges (a DAG) attached to one rule row with a subject kind and trigger event. The trigger is NOT a node in the body; it lives on the workflow row. Every node's params are validated against its input schema; every $ref must point to an upstream node's declared output field. Documents are data, never code. Deterministic workflows contain no AI node; AI-augmented workflows name AI steps explicitly and need org admission. Prefer adapting a shipped template when one fits, then validate the draft before returning it.",
    },
    SkillTopic {
        id: "triggers",
        title: "Triggers, subjects and schedules",
        body: "The trigger lives on the workflow row, not in the document body. subject_kind is one of ticket, board, client, asset, user, invoice, contract or organization; trigger_event names the event that starts it (use the trigger catalogue tool or get_node_schema on trigger.<kind> for valid event types). Scheduled workflows use trigger_event 'trigger.schedule' with a schedule record and typed inputs; manual runs use the workflow's inputs. Keep the subject and trigger consistent with the chosen template and never use an engine lifecycle event. When a workflow needs inputs for manual or scheduled runs, declare them in the document's inputs array with stable keys and types.",
    },
    SkillTopic {
        id: "templates",
        title: "Templates and examples",
        body: "Call list_workflow_templates to see shipped metadata (key, version, category, subject, trigger, deterministic vs ai_augmented, setup needs, steps, example document) and list_workflow_examples for full validated documents. get_workflow_template returns one template's metadata and full document. Start from the closest template when possible, keep its valid edges/parsing, and change only what the user asked for. The AI-augmented triage example names its deterministic fallback; never hide AI steps.",
    },
    SkillTopic {
        id: "people",
        title: "People, channels and recipients",
        body: "Use human.task for a person to do work with evidence; use flow.awaitApproval for a yes/no gate. Use notification.send for staff in-product notifications (userIds array + kind + title), email.send for external email (needs email_transport), sms.send for SMS (needs sms_provider), portal.notify for client portal users, and ticket.comment/internalNote for ticket communication. Never invent user IDs or claim a channel is configured. Use org capabilities to see which transports are enabled; prefer assignee kinds any/role/subject_owner/starter when no concrete user is known. External side-effect steps should be flagged for human review before enabling.",
    },
    SkillTopic {
        id: "human-tasks",
        title: "Human tasks and approvals",
        body: "human.task pauses the run and assigns a person work with a title, instructions, assignee (kind user, role, subject_owner, starter or any), due or expiry policy, optional checklist and structured form fields, and evidence rules. Completion or waiver records who did it, when and what they submitted, and the task output is addressable downstream. Use flow.awaitApproval when the only question is approve or decline. Do not add a human task when the workflow has no human action to perform.",
    },
    SkillTopic {
        id: "data-templates",
        title: "Marula data templates and references",
        body: "To put Marula data in text, create a value.template node whose template contains readable placeholders such as {client.name}, {ticket.number}, {ticket.title}, {user.name} or {contact.name}, and whose fields object maps each exact placeholder name to a literal or a typed upstream reference: {\"client.name\": {\"$ref\":{\"node\":\"<upstream node id>\",\"path\":\"<output field>\"}}}. Downstream email/notification/human-task text params reference the composed output with {\"$ref\":{\"node\":\"message\",\"path\":\"text\"}}. Use value.reference for a standalone typed value. Never write expressions, JS templates or ${...}. Use describe_data_fields and preview_data_template to check tokens and preview rendered text.",
    },
    SkillTopic {
        id: "flow",
        title: "Control flow",
        body: "flow.branch splits on a condition node's answer using true/false labels (or trueLabel/falseLabel); flow.switch handles multiple cases on one value. flow.delay parks for a duration; flow.waitFor/flow.waitForAll/deadline park for events; human.task/awaitApproval park for people. flow.foreach has a capped collection and non-parking body; do not nest foreach. Never create a wait for an event a node in the same workflow emits. Use flow.stop/fail/abandon explicitly on terminal paths, and label error routes 'error' when onError is route.",
    },
    SkillTopic {
        id: "ai-runtime",
        title: "AI-augmented runtime steps",
        body: "decision.ask asks one configured decision surface for atomic structured answers (not idempotent, costs money); ai.completion drafts free text behind a granted surface; ai.transcription transcribes an attachment. AI runtime steps are distinct from AI-assisted authoring. If a draft includes an AI node, set execution_mode to ai_augmented and name ai_requirements; never place an AI step without a deterministic fallback path or human review when the output drives action. If AI is unavailable, do not silently drop the step requirement; explain the setup need.",
    },
    SkillTopic {
        id: "safety",
        title: "Safety, authority and validation",
        body: "Authoring is a draft: never save, enable, send or execute anything. Keep the document least-privilege and subject-scoped; do not hard-code credentials or UUIDs of records that may not exist in this org. Use validate_workflow_draft before the final answer and repair every reported issue (unknown node, bad param, missing required field, dangling edge, unreachable node, bad $ref, unsupported mode). A draft that fails validation must not be presented as ready.",
    },
    SkillTopic {
        id: "lifecycle",
        title: "Studio lifecycle",
        body: "Org workflows start as drafts/paused until setup is confirmed. Side-effecting defaults install paused. Users can fork/duplicate, archive/restore, apply or dismiss template updates; updates are diffed and audited and never silently overwrite custom work. When suggesting setup, name missing capabilities (email_transport, sms_provider, ai_decision_surface, etc.) and explain how to configure them rather than assuming they are enabled.",
    },
    SkillTopic {
        id: "repair",
        title: "Validation repair guide",
        body: "Common fixes: unknown_node_type -> use search_nodes to get a runnable id; node_params -> fetch get_node_schema and satisfy required fields/enums/formats; entry_nodes -> exactly one node with no incoming edge and every node reachable; dangling edge -> add the missing node or remove the edge; bad reference -> make the target upstream and use a path declared in its output schema; mode conflict -> remove execution_mode or set it to match AI nodes. Re-run validate_workflow_draft after each repair.",
    },
];

pub fn guide_json() -> Value {
    json!({
        "version": SKILL_VERSION,
        "nodeCatalogueVersion": node_registry::CATALOGUE_VERSION,
        "nodeCatalogueDigest": node_registry::catalogue_digest(),
        "templateCatalogueDigest": workflow_templates::catalogue_digest(),
        "topics": TOPICS.iter().map(|t| json!({ "id": t.id, "title": t.title, "body": t.body })).collect::<Vec<_>>(),
        "examples": workflow_templates::catalogue().iter().map(|t| t.summary_json()).collect::<Vec<_>>(),
    })
}

pub fn topic_json(id: &str) -> Option<Value> {
    TOPICS
        .iter()
        .find(|t| t.id == id)
        .map(|t| json!({ "id": t.id, "title": t.title, "body": t.body }))
}

/// The short overview appended to the authoring prompt. Full guidance stays
/// available through the topic tool, keeping the prompt compact.
pub fn prompt_overview() -> String {
    let mut out = String::new();
    out.push_str(
        "\nAUTHORING SKILL (product-owned, v1): prefer templates when they fit; use human.task/flow.awaitApproval for people, notification.send/email.send/sms.send/portal.notify for channels, value.template + value.reference for data messages, and never invent IDs or assume a channel is configured. Use search_nodes/get_node_schema/get_node_help/list_workflow_templates/get_workflow_template/get_skill_topic/get_org_capabilities/describe_data_fields/preview_data_template/validate_workflow_draft as needed. Validate the draft before your final answer; never save or enable anything.\n",
    );
    out
}

pub fn examples_json(category: Option<&str>) -> Value {
    let items: Vec<Value> = workflow_templates::catalogue()
        .into_iter()
        .filter(|t| category.is_none_or(|c| t.category == c))
        .map(|t| {
            json!({
                "key": t.key,
                "name": t.name,
                "category": t.category,
                "description": t.description,
                "executionMode": t.execution_mode,
                "steps": t.steps,
                "document": t.document,
            })
        })
        .collect();
    json!({ "examples": items })
}

pub fn data_fields_json(subject_kind: Option<&str>, trigger_event: Option<&str>) -> Value {
    let tokens = [
        "{client.name}",
        "{client.id}",
        "{ticket.number}",
        "{ticket.title}",
        "{ticket.priority}",
        "{user.name}",
        "{user.id}",
        "{contact.name}",
        "{contact.email}",
    ];
    json!({
        "subjectKind": subject_kind,
        "triggerEvent": trigger_event,
        "tokenSyntax": "Plain {name} placeholders in value.template; map each name in fields to a literal or {\"$ref\":{\"node\":\"<upstream id>\",\"path\":\"<output field>\"}}.",
        "tokens": tokens,
        "upstreamContract": "A $ref target must be an upstream node; path must be declared in its output schema. Use get_node_schema to inspect output_schema. Downstream text params reference a value.template node with {\"$ref\":{\"node\":\"<template node id>\",\"path\":\"text\"}}.",
        "notes": "Closed substitution only. No JavaScript, no expressions, no ${...}. Missing placeholders remain literal instead of running code.",
    })
}

pub fn preview_template_json(template: &str, fields: &Value) -> Value {
    let rendered = render(template, fields);
    json!({ "template": template, "rendered": rendered, "fields": fields })
}

pub fn render(template: &str, fields: &Value) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(close) = template[i + 1..].find('}') {
                let name = &template[i + 1..i + 1 + close];
                if !name.is_empty() && !name.contains('{') {
                    let value = fields.get(name).map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                    if let Some(v) = value {
                        out.push_str(&v);
                        i = i + 1 + close + 1;
                        continue;
                    }
                }
            }
        }
        let ch = template[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn json_schema_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "search_nodes",
            "description": "Search executable workflow nodes by plain-language query/family. Returns id, label, summary, category, inputs needed and idempotence.",
            "parameters": { "type": "object", "properties": {
                "query": { "type": "string", "description": "Words like 'email client', 'human task', 'wait', 'AI triage'." },
                "family": { "type": "string", "enum": ["trigger","decision","condition","action","control","value"] }
            } }
        }),
        json!({
            "name": "list_workflow_templates",
            "description": "List shipped workflow templates with metadata and categories. Use a template as a starting point when suitable.",
            "parameters": { "type": "object", "properties": {
                "query": { "type": "string" }, "category": { "type": "string" }, "mode": { "type": "string", "enum": ["deterministic","ai_augmented"] }
            } }
        }),
        json!({
            "name": "get_workflow_template",
            "description": "Return one shipped template's metadata and full example WorkflowDocument.",
            "parameters": { "type": "object", "properties": { "key": { "type": "string" } }, "required": ["key"] }
        }),
        json!({
            "name": "get_node_help",
            "description": "Return a node's complete human authoring metadata: summary, when/when not, field labels/hints/examples, outputs, repeat safety, setup and AI notes.",
            "parameters": { "type": "object", "properties": { "node_id": { "type": "string" } }, "required": ["node_id"] }
        }),
        json!({
            "name": "get_skill_topic",
            "description": "Fetch a workflow-authoring skill topic by id: overview, triggers, templates, people, human-tasks, data-templates, flow, ai-runtime, safety, lifecycle, repair.",
            "parameters": { "type": "object", "properties": { "topic": { "type": "string" } }, "required": ["topic"] }
        }),
        json!({
            "name": "list_workflow_examples",
            "description": "Return validated example workflow documents, optionally filtered by category.",
            "parameters": { "type": "object", "properties": { "category": { "type": "string" } } }
        }),
        json!({
            "name": "get_org_capabilities",
            "description": "Return non-secret org capability booleans (email/SMS/portal/AI setup) so suggestions do not assume unavailable channels or AI.",
            "parameters": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "describe_data_fields",
            "description": "Explain valid data-template tokens and the typed upstream reference contract for this workflow.",
            "parameters": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "preview_data_template",
            "description": "Render a {placeholder} message template with the supplied fields to check it before placing it in a workflow.",
            "parameters": { "type": "object", "properties": {
                "template": { "type": "string" }, "fields": { "type": "object" }
            }, "required": ["template"] }
        }),
        json!({
            "name": "validate_workflow_draft",
            "description": "Validate a candidate WorkflowDocument with the authoritative engine boundary; returns valid plus typed issues with paths and repair hints. Call before the final answer.",
            "parameters": { "type": "object", "properties": { "document": { "type": "object" } }, "required": ["document"] }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_is_versioned_and_complete() {
        let guide = guide_json();
        assert_eq!(guide["version"], json!(SKILL_VERSION));
        assert!(!guide["topics"].as_array().unwrap().is_empty());
        assert!(topic_json("people").is_some());
        assert!(topic_json("nope").is_none());
        assert!(guide["nodeCatalogueDigest"].as_str().unwrap().len() >= 16);
    }

    #[test]
    fn tool_definitions_are_unique_and_bounded_read_only() {
        let defs = json_schema_tool_definitions();
        let mut names: Vec<String> = defs
            .iter()
            .map(|d| d["name"].as_str().expect("tool name").to_string())
            .collect();
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count, "tool names are unique");
        for expected in [
            "search_nodes",
            "get_node_help",
            "list_workflow_templates",
            "get_workflow_template",
            "get_skill_topic",
            "list_workflow_examples",
            "get_org_capabilities",
            "describe_data_fields",
            "preview_data_template",
            "validate_workflow_draft",
        ] {
            assert!(names.iter().any(|n| n == expected), "missing {expected}");
        }
        // Every tool schema is a closed object: the model cannot smuggle
        // unsolicited fields into a bounded read/validate call.
        for def in &defs {
            assert_eq!(def["parameters"]["type"], json!("object"));
            assert!(def["parameters"].get("additionalProperties").is_none());
        }
    }

    #[test]
    fn guide_exposes_the_pack_version_and_tool_surface() {
        let guide = guide_json();
        assert_eq!(guide["version"], json!(SKILL_VERSION));
        assert!(guide["topics"].as_array().unwrap().len() >= 8);
        assert!(!guide["examples"].as_array().unwrap().is_empty());
        let overview = prompt_overview();
        assert!(overview.contains("never save or enable"));
        assert!(overview.contains("validate_workflow_draft"));
    }

    #[test]
    fn data_fields_and_preview_cover_required_tokens() {
        let fields = data_fields_json(Some("ticket"), Some("ticket.created"));
        let tokens = fields["tokens"].as_array().unwrap();
        for token in [
            "{client.name}",
            "{ticket.number}",
            "{ticket.title}",
            "{user.name}",
        ] {
            assert!(tokens.iter().any(|t| t == token), "missing token {token}");
        }
        let preview = preview_template_json(
            "Hi {client.name}: {ticket.number}",
            &json!({"client.name":"Ada","ticket.number":"T-1"}),
        );
        assert_eq!(preview["rendered"], json!("Hi Ada: T-1"));
    }

    #[test]
    fn template_rendering_is_closed_substitution() {
        let out = render("Hello {name}, {missing}", &json!({ "name": "Ada" }));
        assert_eq!(out, "Hello Ada, {missing}");
        // Runtime placeholder names may contain punctuation such as a hyphen.
        assert_eq!(
            render("Hi {first-name}", &json!({ "first-name": "Ada" })),
            "Hi Ada"
        );
        assert_eq!(
            render("${process.env.SECRET}", &json!({})),
            "${process.env.SECRET}"
        );
    }
}
