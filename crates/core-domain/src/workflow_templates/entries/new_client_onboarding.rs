use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::{json, Value};

fn input_defs() -> Value {
    json!([
        {
            "key": "new_client_name",
            "label": "New client name",
            "type": "text",
            "required": false,
            "description": "Name of a new client to create through the normal client path. Leave empty when starting for an existing client."
        },
        {
            "key": "new_client_notes",
            "label": "New client notes",
            "type": "long_text",
            "required": false,
            "description": "Optional notes saved on the new client record."
        },
        {
            "key": "primary_contact_name",
            "label": "Primary contact name",
            "type": "text",
            "required": false,
            "description": "When set, creates a primary contact on the client."
        },
        {
            "key": "primary_contact_email",
            "label": "Primary contact email",
            "type": "text",
            "required": false,
            "description": "Email saved on the primary contact and used for the welcome email when present."
        },
        {
            "key": "site_name",
            "label": "Primary site name",
            "type": "text",
            "required": false,
            "description": "When set, creates a site on the client."
        },
        {
            "key": "account_manager",
            "label": "Account manager",
            "type": "user",
            "required": false,
            "description": "Staff member assigned to the onboarding project tasks when set."
        },
        {
            "key": "start_date",
            "label": "Onboarding due date",
            "type": "date",
            "required": false,
            "description": "Optional YYYY-MM-DD due date applied to the onboarding project tasks."
        },
        {
            "key": "send_welcome_email",
            "label": "Send welcome email",
            "type": "boolean",
            "required": false,
            "default": true,
            "description": "When true and a primary contact email is given, queues the welcome email through the normal outbound path. When the email transport is missing the run records not_configured."
        }
    ])
}

fn client_ref() -> Value {
    json!({ "$ref": { "from": "subject", "path": "client_id" } })
}

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn project_ref() -> Value {
    json!({ "$ref": { "node": "create_project", "path": "projectId" } })
}

fn project_task(id: &str, name: &str, description: &str, dated: bool, assigned: bool) -> Value {
    let mut params = json!({
        "projectId": project_ref(),
        "name": name,
        "description": description
    });
    if let Some(map) = params.as_object_mut() {
        if dated {
            map.insert("dueAt".into(), input_ref("start_date"));
        }
        if assigned {
            map.insert("assigneeId".into(), input_ref("account_manager"));
        }
    }
    json!({ "id": id, "node_type": "projectTask.create", "params": params })
}

fn human_task(
    id: &str,
    title: &str,
    instructions: &str,
    due_in: &str,
    expires_in: &str,
    checklist: &[&str],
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
            "checklist": checklist,
            "evidence": { "requireNote": true }
        }
    })
}

fn edges() -> Value {
    json!([
        { "from": "contact_name_missing", "to": "contact_name_branch" },
        { "from": "contact_name_branch", "to": "site_name_missing", "label": "true" },
        { "from": "contact_name_branch", "to": "contact_email_missing", "label": "false" },
        { "from": "contact_email_missing", "to": "contact_email_branch" },
        { "from": "contact_email_branch", "to": "create_contact_basic", "label": "true" },
        { "from": "contact_email_branch", "to": "create_contact_with_email", "label": "false" },
        { "from": "create_contact_basic", "to": "site_name_missing" },
        { "from": "create_contact_with_email", "to": "site_name_missing" },
        { "from": "site_name_missing", "to": "site_branch" },
        { "from": "site_branch", "to": "project_name", "label": "true" },
        { "from": "site_branch", "to": "create_site", "label": "false" },
        { "from": "create_site", "to": "project_name" },
        { "from": "project_name", "to": "create_project" },
        { "from": "create_project", "to": "account_manager_missing" },
        { "from": "account_manager_missing", "to": "account_manager_branch" },
        { "from": "account_manager_branch", "to": "start_date_missing_unassigned", "label": "true" },
        { "from": "account_manager_branch", "to": "start_date_missing_assigned", "label": "false" },
        { "from": "start_date_missing_unassigned", "to": "start_date_branch_unassigned" },
        { "from": "start_date_branch_unassigned", "to": "task_plan_no_am_no_date", "label": "true" },
        { "from": "start_date_branch_unassigned", "to": "task_plan_no_am_dated", "label": "false" },
        { "from": "task_plan_no_am_no_date", "to": "task_handover_no_am_no_date" },
        { "from": "task_handover_no_am_no_date", "to": "client_record_task" },
        { "from": "task_plan_no_am_dated", "to": "task_handover_no_am_dated" },
        { "from": "task_handover_no_am_dated", "to": "client_record_task" },
        { "from": "start_date_missing_assigned", "to": "start_date_branch_assigned" },
        { "from": "start_date_branch_assigned", "to": "task_plan_am_no_date", "label": "true" },
        { "from": "start_date_branch_assigned", "to": "task_plan_am_dated", "label": "false" },
        { "from": "task_plan_am_no_date", "to": "task_handover_am_no_date" },
        { "from": "task_handover_am_no_date", "to": "client_record_task" },
        { "from": "task_plan_am_dated", "to": "task_handover_am_dated" },
        { "from": "task_handover_am_dated", "to": "client_record_task" },
        { "from": "client_record_task", "to": "portal_task" },
        { "from": "portal_task", "to": "folders_task" },
        { "from": "folders_task", "to": "onboarding_task" },
        { "from": "onboarding_task", "to": "welcome_enabled" },
        { "from": "welcome_enabled", "to": "welcome_branch" },
        { "from": "welcome_branch", "to": "welcome_email_missing", "label": "true" },
        { "from": "welcome_branch", "to": "welcome_task", "label": "false" },
        { "from": "welcome_email_missing", "to": "welcome_email_branch" },
        { "from": "welcome_email_branch", "to": "welcome_task", "label": "true" },
        { "from": "welcome_email_branch", "to": "send_welcome", "label": "false" },
        { "from": "send_welcome", "to": "welcome_task" },
        { "from": "welcome_task", "to": "handover_task" },
        { "from": "handover_task", "to": "stop" }
    ])
}

pub fn template() -> WorkflowTemplate {
    let inputs = input_defs();
    let input_list = inputs.as_array().cloned().unwrap_or_default();
    let nodes = vec![
        json!({ "id": "contact_name_missing", "node_type": "field.isEmpty", "params": { "field": "inputs.primary_contact_name" } }),
        json!({ "id": "contact_name_branch", "node_type": "flow.branch", "params": { "condition": "contact_name_missing" } }),
        json!({ "id": "contact_email_missing", "node_type": "field.isEmpty", "params": { "field": "inputs.primary_contact_email" } }),
        json!({ "id": "contact_email_branch", "node_type": "flow.branch", "params": { "condition": "contact_email_missing" } }),
        json!({
            "id": "create_contact_basic",
            "node_type": "contact.create",
            "params": {
                "clientId": client_ref(),
                "name": input_ref("primary_contact_name"),
                "role": "Primary contact"
            }
        }),
        json!({
            "id": "create_contact_with_email",
            "node_type": "contact.create",
            "params": {
                "clientId": client_ref(),
                "name": input_ref("primary_contact_name"),
                "email": input_ref("primary_contact_email"),
                "role": "Primary contact"
            }
        }),
        json!({ "id": "site_name_missing", "node_type": "field.isEmpty", "params": { "field": "inputs.site_name" } }),
        json!({ "id": "site_branch", "node_type": "flow.branch", "params": { "condition": "site_name_missing" } }),
        json!({
            "id": "create_site",
            "node_type": "site.create",
            "params": {
                "clientId": client_ref(),
                "name": input_ref("site_name")
            }
        }),
        json!({
            "id": "project_name",
            "node_type": "value.template",
            "params": {
                "template": "New client onboarding — {client.name}",
                "fields": { "client.name": { "$ref": { "from": "subject", "path": "name" } } }
            }
        }),
        json!({
            "id": "create_project",
            "node_type": "project.create",
            "params": {
                "clientId": client_ref(),
                "name": { "$ref": { "node": "project_name", "path": "text" } },
                "description": "Onboarding work for the new client, created by the new-client onboarding workflow.",
                "reuseExisting": true
            }
        }),
        json!({ "id": "account_manager_missing", "node_type": "field.isEmpty", "params": { "field": "inputs.account_manager" } }),
        json!({ "id": "account_manager_branch", "node_type": "flow.branch", "params": { "condition": "account_manager_missing" } }),
        json!({ "id": "start_date_missing_unassigned", "node_type": "field.isEmpty", "params": { "field": "inputs.start_date" } }),
        json!({ "id": "start_date_branch_unassigned", "node_type": "flow.branch", "params": { "condition": "start_date_missing_unassigned" } }),
        json!({ "id": "start_date_missing_assigned", "node_type": "field.isEmpty", "params": { "field": "inputs.start_date" } }),
        json!({ "id": "start_date_branch_assigned", "node_type": "flow.branch", "params": { "condition": "start_date_missing_assigned" } }),
        project_task(
            "task_plan_no_am_no_date",
            "Plan the onboarding kick-off",
            "Schedule the onboarding kick-off and confirm the client's main contacts and sites.",
            false,
            false
        ),
        project_task(
            "task_handover_no_am_no_date",
            "Prepare the handover pack",
            "Collect access, backup, monitoring and documentation notes for the client handover.",
            false,
            false
        ),
        project_task(
            "task_plan_no_am_dated",
            "Plan the onboarding kick-off",
            "Schedule the onboarding kick-off and confirm the client's main contacts and sites.",
            true,
            false
        ),
        project_task(
            "task_handover_no_am_dated",
            "Prepare the handover pack",
            "Collect access, backup, monitoring and documentation notes for the client handover.",
            true,
            false
        ),
        project_task(
            "task_plan_am_no_date",
            "Plan the onboarding kick-off",
            "Schedule the onboarding kick-off and confirm the client's main contacts and sites.",
            false,
            true
        ),
        project_task(
            "task_handover_am_no_date",
            "Prepare the handover pack",
            "Collect access, backup, monitoring and documentation notes for the client handover.",
            false,
            true
        ),
        project_task(
            "task_plan_am_dated",
            "Plan the onboarding kick-off",
            "Schedule the onboarding kick-off and confirm the client's main contacts and sites.",
            true,
            true
        ),
        project_task(
            "task_handover_am_dated",
            "Prepare the handover pack",
            "Collect access, backup, monitoring and documentation notes for the client handover.",
            true,
            true
        ),
        human_task(
            "client_record_task",
            "Confirm client record and billing details",
            "Review the client record, primary site and billing contact details. Correct anything missing and record what you confirmed. Link the client record in your completion note.",
            "1d",
            "7d",
            &[
                "Confirm the client record details are correct",
                "Confirm the primary site and billing contact details",
                "Note any gaps to fix before handover",
            ],
        ),
        human_task(
            "portal_task",
            "Prepare portal access",
            "Invite the agreed client contacts through the portal invitation flow. Never create or share a password in notes. Record who was invited and whether portal access is intentionally not offered.",
            "2d",
            "7d",
            &[
                "Invite the agreed contacts to the portal",
                "Confirm the invited contacts received the normal invitation",
                "Record what was done or that portal access is intentionally not offered",
            ],
        ),
        human_task(
            "folders_task",
            "Set up shared folders and credential structure",
            "Create the client document folders or knowledge-base structure and any credential folders using the existing vault and documents features. Record links to what you created. Do not copy credentials into notes or start a second storage model.",
            "3d",
            "7d",
            &[
                "Create the client document or knowledge-base folders",
                "Create or confirm credential folders in the existing vault",
                "Record links to the folders in the completion note",
            ],
        ),
        human_task(
            "onboarding_task",
            "Confirm onboarding project and tasks",
            "Confirm the onboarding project and its tasks appear in the normal project task views and Today/My work. Adjust assignees and due dates if the client agreed something different.",
            "1d",
            "7d",
            &[
                "Confirm the onboarding project exists",
                "Confirm the onboarding tasks appear in project task views",
                "Adjust assignees or due dates if needed",
            ],
        ),
        json!({ "id": "welcome_enabled", "node_type": "field.equals", "params": { "field": "inputs.send_welcome_email", "value": true } }),
        json!({ "id": "welcome_branch", "node_type": "flow.branch", "params": { "condition": "welcome_enabled" } }),
        json!({ "id": "welcome_email_missing", "node_type": "field.isEmpty", "params": { "field": "inputs.primary_contact_email" } }),
        json!({ "id": "welcome_email_branch", "node_type": "flow.branch", "params": { "condition": "welcome_email_missing" } }),
        json!({
            "id": "send_welcome",
            "node_type": "email.send",
            "params": {
                "to": input_ref("primary_contact_email"),
                "subject": "Welcome to our client portal",
                "body": "Hello,\n\nThank you for choosing us. Your onboarding work has started and our team will contact you about portal access, shared folders and handover. If you have any questions, reply to this message.\n\nRegards,\nThe team"
            }
        }),
        human_task(
            "welcome_task",
            "Record welcome communication state",
            "If the welcome email was queued, link the sent message. If it was skipped because email transport is not configured or the organisation chose not to send it, record that state honestly. Never record a sent state when no message was queued.",
            "2d",
            "7d",
            &[
                "Check the welcome email delivery state on the run",
                "Link the queued message when one exists",
                "Record why it was skipped when no message was queued",
            ],
        ),
        human_task(
            "handover_task",
            "Complete handover setup",
            "Finish the handover checklist and record evidence notes for each item. Hand off contract and rate setup to the billing flow; do not create contracts, quotes or invoices here.",
            "7d",
            "14d",
            &[
                "Contract and rate setup confirmed in the billing flow",
                "Access review completed",
                "Backup and monitoring handover completed",
                "Documentation handed over",
            ],
        ),
        json!({ "id": "stop", "node_type": "flow.stop", "params": {} }),
    ];

    WorkflowTemplate {
        key: "new-client-onboarding".into(),
        version: 1,
        name: "New-client onboarding".into(),
        description: "A checklist-driven onboarding workflow for a client: creates the client record when needed, sets up the contact, site and onboarding tasks, sends the welcome email honestly, and gates completion on six assigned human steps with evidence or a recorded waiver.".into(),
        category: "onboarding".into(),
        tags: vec![
            "default".into(),
            "onboarding".into(),
            "client".into(),
            "checklist".into(),
            "human-task".into(),
        ],
        subject_kind: AutomationSubjectKind::Client,
        trigger_kind: "manual".into(),
        trigger_event: Some("trigger.manual".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: input_list,
        steps: vec![
            "Create the client through the normal path when new-client details are supplied, then add the primary contact and site when given".into(),
            "Confirm the client record and billing contact details with an evidence note".into(),
            "Prepare portal access through the portal invitation flow and record what was done or that it is intentionally not offered".into(),
            "Set up shared document folders and credential structure in the existing features and record links".into(),
            "Create the onboarding project and tasks, assign them to the account manager when supplied, and confirm they appear in project task views".into(),
            "Send or skip the welcome email honestly and record the delivery state".into(),
            "Complete handover setup: contract and rate, access review, backup and monitoring, documentation".into(),
        ],
        version_notes: "Initial deterministic new-client onboarding template with six required human steps, evidence gates and recorded waivers.".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 6,
            "execution_mode": "deterministic",
            "subject_kinds": ["client"],
            "duplicate_policy": "refuse_active",
            "allow_new_subject": true,
            "inputs": inputs,
            "nodes": nodes,
            "edges": edges()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::WorkflowDocument;

    #[test]
    fn template_metadata_and_document_validate() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, "new-client-onboarding");
        assert_eq!(template.version, 1);
        assert_eq!(template.subject_kind, AutomationSubjectKind::Client);
        assert_eq!(template.trigger_kind, "manual");
        assert_eq!(template.trigger_event.as_deref(), Some("trigger.manual"));
        assert_eq!(template.execution_mode, "deterministic");
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        assert!(!template.steps.is_empty());
        assert!(!template.inputs.is_empty());
        assert!(!template.description.trim().is_empty());
        assert!(!template.version_notes.trim().is_empty());
    }

    #[test]
    fn document_enforces_new_subject_and_duplicate_policy_without_ai() {
        let document = template().document;
        let doc = WorkflowDocument::parse(&document).expect("document validates");
        assert!(doc.allow_new_subject);
        assert!(doc.refuses_duplicate_active());
        assert_eq!(doc.duplicate_policy.as_str(), "refuse_active");
        assert_eq!(doc.effective_execution_mode().as_str(), "deterministic");
        assert!(!doc.uses_ai());
        assert_eq!(doc.subject_kinds, vec![AutomationSubjectKind::Client]);
        let input_keys: Vec<&str> = doc.inputs.iter().map(|i| i.key.as_str()).collect();
        assert!(input_keys.contains(&"new_client_name"));
        assert!(input_keys.contains(&"new_client_notes"));
        assert!(input_keys.contains(&"primary_contact_email"));
        assert!(input_keys.contains(&"send_welcome_email"));
    }

    #[test]
    fn required_steps_are_evidence_gated_human_tasks_with_due_dates() {
        let template = template();
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        let human_tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|n| n.node_type == "human.task")
            .collect();
        assert_eq!(human_tasks.len(), 6, "six required onboarding steps");
        let mut titles = Vec::new();
        for node in human_tasks {
            let spec = crate::workflow_tasks::HumanTaskSpec::from_params(&node.params)
                .unwrap_or_else(|e| panic!("{} task spec: {e}", node.id));
            assert_eq!(spec.assignee.kind.as_str(), "starter");
            assert!(
                spec.due_in_secs.is_some(),
                "{} has a relative due date",
                node.id
            );
            assert!(spec.expires_in_secs > 0, "{} has an expiry", node.id);
            assert!(
                spec.evidence.require_note,
                "{} requires an evidence note",
                node.id
            );
            assert!(
                !spec.checklist.is_empty(),
                "{} carries a checklist",
                node.id
            );
            titles.push(spec.title);
        }
        for expected in [
            "Confirm client record and billing details",
            "Prepare portal access",
            "Set up shared folders and credential structure",
            "Confirm onboarding project and tasks",
            "Record welcome communication state",
            "Complete handover setup",
        ] {
            assert!(
                titles.iter().any(|t| t.as_str() == expected),
                "missing step {expected}"
            );
        }
    }

    #[test]
    fn document_uses_executable_seam_actions_and_never_claims_a_sent_email() {
        let document = template().document;
        let doc = WorkflowDocument::parse(&document).expect("document validates");
        let types: Vec<&str> = doc.nodes.iter().map(|n| n.node_type.as_str()).collect();
        for expected in [
            "contact.create",
            "site.create",
            "project.create",
            "projectTask.create",
            "email.send",
            "human.task",
        ] {
            assert!(types.contains(&expected), "missing node type {expected}");
        }
        let text = document.to_string();
        assert!(!text.contains("\"sent\":true"));
        assert!(!text.contains("\"deliveryState\":\"sent\""));
    }
}
