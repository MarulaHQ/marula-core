//! Default major-incident communications workflow (issue #418).
//!
//! Deterministic and manual by default. Every update carries an explicit
//! audience; internal and in-house updates can never notify contacts, and
//! client-visible notices send through the normal ticket note and email
//! ledger paths. Member tickets, clients and contacts are derived from the
//! existing `major_incident` ticket links, never a parallel incident record.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::{WorkflowTemplate, MAJOR_INCIDENT_COMMS_KEY};
use serde_json::{json, Value};

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn node_ref(node: &str, path: &str) -> Value {
    json!({ "$ref": { "node": node, "path": path } })
}

fn inputs() -> Value {
    json!([
        {
            "key": "incident_summary",
            "label": "Incident summary",
            "type": "long_text",
            "required": false,
            "description": "Plain-language summary shown to the incident lead when confirming impact and audiences."
        },
        {
            "key": "impact_summary",
            "label": "Impact summary",
            "type": "long_text",
            "required": false,
            "description": "Initial assessment of who and what is affected. The incident lead confirms or edits it."
        },
        {
            "key": "affected_clients",
            "label": "Affected clients",
            "type": "text",
            "required": false,
            "description": "Optional comma-separated client ids or names. Leave blank to derive affected clients from major-incident member tickets."
        },
        {
            "key": "affected_services",
            "label": "Affected services",
            "type": "text",
            "required": false,
            "description": "Optional list of affected services or systems. The workflow never invents services."
        },
        {
            "key": "internal_responders",
            "label": "Internal responders",
            "type": "text",
            "required": false,
            "description": "Optional comma-separated staff names or ids on the incident response."
        },
        {
            "key": "client_contacts",
            "label": "Client contacts",
            "type": "text",
            "required": false,
            "description": "Optional comma-separated client contact emails. Leave blank to derive contacts from linked member clients."
        },
        {
            "key": "update_cadence",
            "label": "Update cadence",
            "type": "text",
            "required": false,
            "default": "Every 2 hours until resolved",
            "description": "How often status updates are expected while the incident is open."
        },
        {
            "key": "next_update_at",
            "label": "Next update due",
            "type": "text",
            "required": false,
            "description": "Optional next scheduled update time, for example 2027-01-02T16:00:00Z."
        },
        {
            "key": "incident_lead",
            "label": "Incident lead",
            "type": "user",
            "required": false,
            "description": "Optional staff member leading the incident response. The lead confirms or changes this in the impact step."
        },
        {
            "key": "member_ticket_ids",
            "label": "Member ticket ids",
            "type": "text",
            "required": false,
            "description": "Optional comma-separated ticket UUIDs to link to this incident as major-incident members before deriving the audience."
        },
        {
            "key": "initial_subject_template",
            "label": "Initial notice email subject",
            "type": "text",
            "required": false,
            "default": "[{{ticket.number}}] Major incident update: {{ticket.summary}}",
            "description": "Subject line for the initial notice email. Uses the closed ticket email variables."
        },
        {
            "key": "initial_notice_template",
            "label": "Initial notice guidance",
            "type": "long_text",
            "required": false,
            "default": "Write the initial client notice: state what is affected, what you are doing now, when the next update will come, and that this is an active incident. Never include internal-only notes, investigations or credentials. Edit the wording for the affected audience before posting it.",
            "description": "Organisation-editable guidance shown on the initial notice task and used as the starting point for the client message."
        },
        {
            "key": "update_subject_template",
            "label": "Status update email subject",
            "type": "text",
            "required": false,
            "default": "[{{ticket.number}}] Incident status update: {{ticket.summary}}",
            "description": "Subject line for ongoing status update emails."
        },
        {
            "key": "resolution_subject_template",
            "label": "Resolution notice email subject",
            "type": "text",
            "required": false,
            "default": "[{{ticket.number}}] Incident resolved: {{ticket.summary}}",
            "description": "Subject line for the resolution notice email."
        },
        {
            "key": "resolution_notice_template",
            "label": "Resolution notice guidance",
            "type": "long_text",
            "required": false,
            "default": "Write the resolution notice: confirm the incident is resolved, summarise what users should do now, and say how the post-incident review will follow up. Keep internal root-cause notes and credentials out of the client-visible message.",
            "description": "Organisation-editable guidance shown on the resolution notice task."
        },
        {
            "key": "review_instructions",
            "label": "Post-incident review guidance",
            "type": "long_text",
            "required": false,
            "default": "Record the root cause, the actions taken, the follow-up actions with owners, and the evidence that supports them. Complete or waive this task with a reason so the communications run can finish.",
            "description": "Instructions shown on the post-incident review task."
        }
    ])
}

fn human_task(
    id: &str,
    title: &str,
    instructions: Value,
    due_in: &str,
    expires_in: &str,
    fields: Value,
    checklist: Value,
) -> Value {
    json!({
        "id": id,
        "node_type": "human.task",
        "params": {
            "title": title,
            "instructions": instructions,
            "assignee": { "kind": "starter" },
            "dueIn": due_in,
            "expiresIn": expires_in,
            "onExpiry": "fail",
            "fields": fields,
            "checklist": checklist,
            "evidence": { "requireNote": true, "minAttachments": 0 }
        }
    })
}

fn update_node(
    id: &str,
    audience: &str,
    phase: &str,
    body: Value,
    author: Value,
    email_to: Option<Value>,
    email_subject: Option<Value>,
) -> Value {
    let mut params = json!({
        "audience": audience,
        "phase": phase,
        "body": body,
        "authorId": author
    });
    if let Some(map) = params.as_object_mut() {
        if let Some(to) = email_to {
            map.insert("emailTo".into(), to);
        }
        if let Some(subject) = email_subject {
            map.insert("emailSubject".into(), subject);
        }
    }
    json!({ "id": id, "node_type": "incident.recordUpdate", "params": params })
}

fn branch(id: &str, condition: &str) -> Value {
    json!({ "id": id, "node_type": "flow.branch", "params": { "condition": condition } })
}

fn document() -> Value {
    let nodes = vec![
        json!({ "id": "check_manual_start", "node_type": "field.isEmpty", "params": { "field": "event.link_type" } }),
        branch("branch_manual_start", "check_manual_start"),
        json!({ "id": "check_major_incident_link", "node_type": "field.equals", "params": { "field": "event.link_type", "value": "major_incident" } }),
        branch("branch_major_incident_link", "check_major_incident_link"),
        json!({ "id": "check_link_active", "node_type": "field.equals", "params": { "field": "event.linked", "value": true } }),
        branch("branch_link_active", "check_link_active"),
        json!({ "id": "audience", "node_type": "incident.audience", "params": {} }),
        human_task(
            "confirm_impact",
            "Confirm impact and audiences",
            node_ref("audience", "summary"),
            "30m",
            "4h",
            json!([
                {
                    "key": "incident_lead",
                    "label": "Incident lead",
                    "type": "user",
                    "required": true,
                    "description": "Staff member who owns incident communications."
                },
                {
                    "key": "impact_confirmed",
                    "label": "Confirmed impact",
                    "type": "long_text",
                    "required": true,
                    "description": "What is affected and who needs to know. Adjust the derived impact from the member links if needed."
                },
                {
                    "key": "affected_clients",
                    "label": "Affected clients",
                    "type": "long_text",
                    "required": true,
                    "description": "Client ids or names confirmed for this incident. Write none when no client is affected."
                },
                {
                    "key": "client_contacts",
                    "label": "Client contacts to notify",
                    "type": "long_text",
                    "required": true,
                    "description": "Confirmed contact emails or ids. Write none when no client contact is notified."
                },
                {
                    "key": "affected_services",
                    "label": "Affected services",
                    "type": "text",
                    "required": false,
                    "description": "Affected services or systems, if any."
                },
                {
                    "key": "internal_responders",
                    "label": "Internal responders",
                    "type": "text",
                    "required": false,
                    "description": "Staff responders on the incident."
                },
                {
                    "key": "update_cadence",
                    "label": "Update cadence",
                    "type": "text",
                    "required": false,
                    "description": "How often updates will be posted."
                },
                {
                    "key": "next_update_at",
                    "label": "Next update due",
                    "type": "text",
                    "required": false,
                    "description": "When the next update is due."
                }
            ]),
            json!([
                "Review the member tickets, affected clients and contacts derived from the major-incident links.",
                "Record the incident lead and confirm who is notified internally and externally.",
                "Keep restricted clients out of the confirmed audience if you cannot see them."
            ])
        ),
        json!({ "id": "check_confirm_completed", "node_type": "field.equals", "params": { "field": "nodes.confirm_impact.outcome", "value": "completed" } }),
        branch("branch_confirm_completed", "check_confirm_completed"),
        json!({
            "id": "assign_incident_lead",
            "node_type": "ticket.assign",
            "params": { "userId": node_ref("confirm_impact", "fields.incident_lead") }
        }),
        human_task(
            "initial_notice",
            "Send the initial notice",
            input_ref("initial_notice_template"),
            "1h",
            "24h",
            json!([
                {
                    "key": "client_message",
                    "label": "Client-visible initial notice",
                    "type": "long_text",
                    "required": true,
                    "description": "The message posted as a client-visible ticket update and emailed to the selected contacts."
                },
                {
                    "key": "notify_contacts",
                    "label": "Email recipients",
                    "type": "text",
                    "required": true,
                    "description": "Comma-separated client contact emails to notify, or none to post the ticket update only."
                }
            ]),
            json!([
                "Write the initial notice for the people affected by the incident.",
                "Enter the confirmed client contacts, or none to leave the update on the ticket and portal only.",
                "Do not include internal notes, investigation details or credentials in the client-visible message."
            ])
        ),
        json!({ "id": "check_initial_completed", "node_type": "field.equals", "params": { "field": "nodes.initial_notice.outcome", "value": "completed" } }),
        branch("branch_initial_completed", "check_initial_completed"),
        update_node(
            "initial_update",
            "client_visible",
            "initial",
            node_ref("initial_notice", "fields.client_message"),
            node_ref("initial_notice", "completedBy"),
            Some(node_ref("initial_notice", "fields.notify_contacts")),
            Some(input_ref("initial_subject_template")),
        ),
        human_task(
            "status_update",
            "Post the next status update",
            json!("Post the ongoing status update: record a staff internal handoff note, optionally an in-house update for the portal IT-manager tier, and a client-visible update. Escalate ownership when the next owner changes. Enter the next update time in the note so the timeline shows when the next update is due."),
            "2h",
            "24h",
            json!([
                {
                    "key": "internal_handoff_note",
                    "label": "Internal status note",
                    "type": "long_text",
                    "required": true,
                    "description": "Staff-only status and handoff note. Never shown to clients or portal users."
                },
                {
                    "key": "client_update",
                    "label": "Client-visible status update",
                    "type": "long_text",
                    "required": true,
                    "description": "The update posted as client-visible and emailed to the selected contacts."
                },
                {
                    "key": "in_house_update",
                    "label": "In-house update",
                    "type": "long_text",
                    "required": false,
                    "description": "Optional in-house update visible only to staff and the portal IT-manager tier."
                },
                {
                    "key": "notify_contacts",
                    "label": "Email recipients",
                    "type": "text",
                    "required": true,
                    "description": "Comma-separated client contact emails to notify, or none to post only on the ticket and portal."
                },
                {
                    "key": "next_owner",
                    "label": "Next owner",
                    "type": "user",
                    "required": false,
                    "description": "Staff owner for the next update, when ownership changes."
                },
                {
                    "key": "next_update_at",
                    "label": "Next update due",
                    "type": "text",
                    "required": false,
                    "description": "When the next update is due, for example 2027-01-02T16:00:00Z."
                }
            ]),
            json!([
                "Record what changed, what is still affected and who owns the next update.",
                "Keep internal investigation details out of the client-visible update.",
                "Set the next owner and next update time when they change."
            ])
        ),
        json!({ "id": "check_status_completed", "node_type": "field.equals", "params": { "field": "nodes.status_update.outcome", "value": "completed" } }),
        branch("branch_status_completed", "check_status_completed"),
        update_node(
            "status_internal_update",
            "internal",
            "status",
            node_ref("status_update", "fields.internal_handoff_note"),
            node_ref("status_update", "completedBy"),
            None,
            None,
        ),
        json!({ "id": "status_in_house_empty", "node_type": "field.isEmpty", "params": { "field": "nodes.status_update.fields.in_house_update" } }),
        branch("branch_status_in_house", "status_in_house_empty"),
        update_node(
            "status_in_house_update",
            "in_house_update",
            "status",
            node_ref("status_update", "fields.in_house_update"),
            node_ref("status_update", "completedBy"),
            None,
            None,
        ),
        update_node(
            "status_client_update",
            "client_visible",
            "status",
            node_ref("status_update", "fields.client_update"),
            node_ref("status_update", "completedBy"),
            Some(node_ref("status_update", "fields.notify_contacts")),
            Some(input_ref("update_subject_template")),
        ),
        json!({ "id": "status_next_owner_empty", "node_type": "field.isEmpty", "params": { "field": "nodes.status_update.fields.next_owner" } }),
        branch("branch_status_next_owner", "status_next_owner_empty"),
        json!({
            "id": "assign_status_next_owner",
            "node_type": "ticket.assign",
            "params": { "userId": node_ref("status_update", "fields.next_owner") }
        }),
        human_task(
            "internal_handoff",
            "Record the internal handoff",
            json!("Record a staff-only shift handoff note and the next owner. The workflow posts the internal note and assigns the incident ticket to the next owner. This handoff is never visible to clients or the portal."),
            "2h",
            "24h",
            json!([
                {
                    "key": "handoff_note",
                    "label": "Handoff note",
                    "type": "long_text",
                    "required": true,
                    "description": "What the next owner needs to know. Staff-only."
                },
                {
                    "key": "next_owner",
                    "label": "Next owner",
                    "type": "user",
                    "required": true,
                    "description": "Staff member taking ownership for the next shift."
                }
            ]),
            json!([
                "Record the shift handoff for the next owner.",
                "Keep the note staff-only and name the next owner."
            ])
        ),
        json!({ "id": "check_handoff_completed", "node_type": "field.equals", "params": { "field": "nodes.internal_handoff.outcome", "value": "completed" } }),
        branch("branch_handoff_completed", "check_handoff_completed"),
        update_node(
            "handoff_note_update",
            "internal",
            "handoff",
            node_ref("internal_handoff", "fields.handoff_note"),
            node_ref("internal_handoff", "completedBy"),
            None,
            None,
        ),
        json!({
            "id": "handoff_assign",
            "node_type": "ticket.assign",
            "params": { "userId": node_ref("internal_handoff", "fields.next_owner") }
        }),
        human_task(
            "resolution_notice",
            "Send the resolution notice",
            input_ref("resolution_notice_template"),
            "30m",
            "24h",
            json!([
                {
                    "key": "resolution_summary",
                    "label": "Client-visible resolution notice",
                    "type": "long_text",
                    "required": true,
                    "description": "The resolution message posted as client-visible and emailed to selected contacts."
                },
                {
                    "key": "notify_contacts",
                    "label": "Email recipients",
                    "type": "text",
                    "required": true,
                    "description": "Comma-separated client contact emails to notify, or none to post the resolution on the ticket and portal only."
                }
            ]),
            json!([
                "Confirm the incident is resolved and write what clients need to know now.",
                "Keep internal root-cause notes and credentials out of the client-visible message.",
                "Enter the confirmed client contacts, or none for ticket and portal only."
            ])
        ),
        json!({ "id": "check_resolution_completed", "node_type": "field.equals", "params": { "field": "nodes.resolution_notice.outcome", "value": "completed" } }),
        branch("branch_resolution_completed", "check_resolution_completed"),
        update_node(
            "resolution_update",
            "client_visible",
            "resolution",
            node_ref("resolution_notice", "fields.resolution_summary"),
            node_ref("resolution_notice", "completedBy"),
            Some(node_ref("resolution_notice", "fields.notify_contacts")),
            Some(input_ref("resolution_subject_template")),
        ),
        human_task(
            "post_incident_review",
            "Complete the post-incident review",
            input_ref("review_instructions"),
            "7d",
            "14d",
            json!([
                {
                    "key": "root_cause",
                    "label": "Root cause",
                    "type": "long_text",
                    "required": true,
                    "description": "What caused the incident, recorded after the resolution notice."
                },
                {
                    "key": "follow_up_actions",
                    "label": "Follow-up actions",
                    "type": "long_text",
                    "required": true,
                    "description": "Actions to prevent recurrence, each with an owner and due date."
                },
                {
                    "key": "evidence",
                    "label": "Evidence",
                    "type": "text",
                    "required": true,
                    "description": "Link or reference to the review record, timeline or supporting evidence."
                }
            ]),
            json!([
                "Record the root cause and follow-up actions with owners and due dates.",
                "Reference the evidence supporting the review.",
                "Complete or waive this task with a reason so the communications run can finish."
            ])
        ),
        json!({ "id": "stop", "node_type": "flow.stop", "params": {} }),
    ];

    let edges = json!([
        { "from": "check_manual_start", "to": "branch_manual_start" },
        { "from": "branch_manual_start", "to": "audience", "label": "true" },
        { "from": "branch_manual_start", "to": "check_major_incident_link", "label": "false" },
        { "from": "check_major_incident_link", "to": "branch_major_incident_link" },
        { "from": "branch_major_incident_link", "to": "check_link_active", "label": "true" },
        { "from": "branch_major_incident_link", "to": "stop", "label": "false" },
        { "from": "check_link_active", "to": "branch_link_active" },
        { "from": "branch_link_active", "to": "audience", "label": "true" },
        { "from": "branch_link_active", "to": "stop", "label": "false" },
        { "from": "audience", "to": "confirm_impact" },
        { "from": "confirm_impact", "to": "check_confirm_completed" },
        { "from": "check_confirm_completed", "to": "branch_confirm_completed" },
        { "from": "branch_confirm_completed", "to": "assign_incident_lead", "label": "true" },
        { "from": "branch_confirm_completed", "to": "initial_notice", "label": "false" },
        { "from": "assign_incident_lead", "to": "initial_notice" },
        { "from": "initial_notice", "to": "check_initial_completed" },
        { "from": "check_initial_completed", "to": "branch_initial_completed" },
        { "from": "branch_initial_completed", "to": "initial_update", "label": "true" },
        { "from": "branch_initial_completed", "to": "status_update", "label": "false" },
        { "from": "initial_update", "to": "status_update" },
        { "from": "status_update", "to": "check_status_completed" },
        { "from": "check_status_completed", "to": "branch_status_completed" },
        { "from": "branch_status_completed", "to": "status_internal_update", "label": "true" },
        { "from": "branch_status_completed", "to": "internal_handoff", "label": "false" },
        { "from": "status_internal_update", "to": "status_in_house_empty" },
        { "from": "status_in_house_empty", "to": "branch_status_in_house" },
        { "from": "branch_status_in_house", "to": "status_client_update", "label": "true" },
        { "from": "branch_status_in_house", "to": "status_in_house_update", "label": "false" },
        { "from": "status_in_house_update", "to": "status_client_update" },
        { "from": "status_client_update", "to": "status_next_owner_empty" },
        { "from": "status_next_owner_empty", "to": "branch_status_next_owner" },
        { "from": "branch_status_next_owner", "to": "internal_handoff", "label": "true" },
        { "from": "branch_status_next_owner", "to": "assign_status_next_owner", "label": "false" },
        { "from": "assign_status_next_owner", "to": "internal_handoff" },
        { "from": "internal_handoff", "to": "check_handoff_completed" },
        { "from": "check_handoff_completed", "to": "branch_handoff_completed" },
        { "from": "branch_handoff_completed", "to": "handoff_note_update", "label": "true" },
        { "from": "branch_handoff_completed", "to": "resolution_notice", "label": "false" },
        { "from": "handoff_note_update", "to": "handoff_assign" },
        { "from": "handoff_assign", "to": "resolution_notice" },
        { "from": "resolution_notice", "to": "check_resolution_completed" },
        { "from": "check_resolution_completed", "to": "branch_resolution_completed" },
        { "from": "branch_resolution_completed", "to": "resolution_update", "label": "true" },
        { "from": "branch_resolution_completed", "to": "post_incident_review", "label": "false" },
        { "from": "resolution_update", "to": "post_incident_review" },
        { "from": "post_incident_review", "to": "stop" }
    ]);
    json!({
        "version": "1",
        "loop_max_depth": 10,
        "execution_mode": "deterministic",
        "subject_kinds": ["ticket"],
        "duplicate_policy": "refuse_active",
        "inputs": inputs(),
        "nodes": nodes,
        "edges": edges
    })
}

pub fn template() -> WorkflowTemplate {
    let document = document();
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: MAJOR_INCIDENT_COMMS_KEY.into(),
        version: 1,
        name: "Major-incident comms".into(),
        description: "Runs major-incident communications on the incident ticket: derives the audience from major-incident member links, confirms impact, posts audience-explicit internal, in-house and client-visible updates with email through the outbound ledger, records handoffs, sends the resolution notice and leaves a post-incident review task. Works with AI off.".into(),
        category: "tickets".into(),
        tags: vec![
            "default".into(),
            "ticket".into(),
            "incident".into(),
            "communications".into(),
        ],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "manual".into(),
        trigger_event: Some("trigger.manual".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Confirm impact and audiences: derive member tickets, clients and contacts from major-incident links and let the incident lead confirm the audience.".into(),
            "Send the initial notice: post an explicit client-visible update and email the selected client contacts through the outbound ledger.".into(),
            "Post ongoing status updates: record staff-only internal notes, optional in-house updates and client-visible updates with recorded delivery and next owner.".into(),
            "Record an internal handoff: staff-only shift note and assignment to the next owner through the ticket assignment path.".into(),
            "Send the resolution notice: client-visible update plus logged email, separate from the review task.".into(),
            "Complete the post-incident review task with root cause, follow-up actions and evidence; required tasks gate completion and waivers record a reason and actor.".into(),
        ],
        version_notes: "Initial deterministic major-incident communications workflow.".into(),
        install_by_default: true,
        external_side_effects: true,
        document,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::{DuplicatePolicy, WorkflowDocument};

    fn parsed() -> (WorkflowTemplate, WorkflowDocument) {
        let template = template();
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        (template, doc)
    }

    #[test]
    fn major_incident_comms_metadata_and_policy_are_complete() {
        let (template, doc) = parsed();
        template.validate().expect("template validates");
        assert_eq!(template.key, MAJOR_INCIDENT_COMMS_KEY);
        assert_eq!(template.key, "major-incident-comms");
        assert_eq!(template.version, 1);
        assert_eq!(template.subject_kind, AutomationSubjectKind::Ticket);
        assert_eq!(template.trigger_kind, "manual");
        assert_eq!(template.trigger_event.as_deref(), Some("trigger.manual"));
        assert_eq!(template.execution_mode, "deterministic");
        assert!(template.ai_requirements.is_empty());
        assert!(template.deterministic_fallback.is_none());
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        assert_eq!(doc.duplicate_policy, DuplicatePolicy::RefuseActive);
        assert!(!doc.uses_ai());
        assert!(doc.loop_max_depth >= 6, "one resume per human task");
        assert!(!template.description.trim().is_empty());
        assert!(!template.steps.is_empty());
        assert_eq!(template.steps.len(), 6);
    }

    #[test]
    fn major_incident_comms_has_the_required_steps_and_audience_explicit_updates() {
        let (_template, doc) = parsed();
        let tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|n| n.node_type == "human.task")
            .collect();
        assert_eq!(tasks.len(), 6, "one human task per default step");
        for title in [
            "Confirm impact and audiences",
            "Send the initial notice",
            "Post the next status update",
            "Record the internal handoff",
            "Send the resolution notice",
            "Complete the post-incident review",
        ] {
            assert!(
                tasks.iter().any(|t| t.params["title"] == json!(title)),
                "missing task {title}"
            );
        }
        for task in &tasks {
            assert!(task.params["dueIn"].is_string(), "task has a due date");
            assert!(task.params["expiresIn"].is_string(), "task has an expiry");
            assert_eq!(task.params["assignee"]["kind"], json!("starter"));
            assert!(!task.params["fields"].as_array().unwrap().is_empty());
        }
        assert!(doc.nodes.iter().any(|n| n.node_type == "incident.audience"));
        let updates: Vec<_> = doc
            .nodes
            .iter()
            .filter(|n| n.node_type == "incident.recordUpdate")
            .collect();
        assert!(updates.len() >= 4);
        for update in &updates {
            let audience = update.params["audience"].as_str().expect("audience explicit");
            assert!(matches!(audience, "internal" | "in_house_update" | "client_visible"));
            if audience != "client_visible" {
                assert!(
                    update.params.get("emailTo").is_none(),
                    "{} must not notify contacts",
                    update.id
                );
            }
        }
        assert!(updates.iter().any(|u| u.params["audience"] == json!("internal")));
        assert!(updates.iter().any(|u| u.params["audience"] == json!("in_house_update")));
        assert!(updates.iter().any(|u| u.params["audience"] == json!("client_visible")));
        assert!(updates.iter().any(|u| u.params["phase"] == json!("initial")));
        assert!(updates.iter().any(|u| u.params["phase"] == json!("resolution")));
        assert!(doc.nodes.iter().any(|n| n.node_type == "ticket.assign"));
    }

    #[test]
    fn major_incident_comms_inputs_are_optional_and_templates_have_defaults() {
        let (_template, doc) = parsed();
        for input in &doc.inputs {
            assert!(!input.required, "{} must stay optional for event starts", input.key);
        }
        for key in [
            "initial_subject_template",
            "initial_notice_template",
            "update_subject_template",
            "resolution_subject_template",
            "resolution_notice_template",
            "review_instructions",
        ] {
            let input = doc
                .inputs
                .iter()
                .find(|i| i.key == key)
                .unwrap_or_else(|| panic!("missing input {key}"));
            assert!(input.default.is_some(), "{key} has an editable default");
        }
    }
}
