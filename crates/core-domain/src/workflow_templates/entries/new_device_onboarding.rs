//! Default new-device onboarding workflow (issue #410).
//!
//! Starts from a client record (creating the device asset through the normal
//! asset path), an existing asset record (linking it), or the studio. Every
//! required checkout step is an evidence-gated human task, and follow-up work
//! is materialised as ordinary assigned project tasks with due dates. Works
//! with AI off and never deploys an agent, prints a label or copies a secret
//! value on its own.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::{json, Value};

fn inputs() -> Value {
    json!([
        {
            "key": "client_id",
            "label": "Client",
            "type": "text",
            "required": false,
            "description": "Client UUID that owns the device. Required when starting without an asset subject (for example from the client record start form)."
        },
        {
            "key": "existing_asset_id",
            "label": "Existing asset",
            "type": "text",
            "required": false,
            "description": "Existing asset UUID to link instead of creating a new device record. When client_id is supplied the asset must belong to that client."
        },
        {
            "key": "site_id",
            "label": "Site",
            "type": "text",
            "required": false,
            "description": "Optional site UUID on the client where the device is installed."
        },
        {
            "key": "device_name",
            "label": "Device name",
            "type": "text",
            "required": false,
            "description": "Name of the new device asset. Required when creating a new asset."
        },
        {
            "key": "device_type",
            "label": "Device type",
            "type": "text",
            "required": false,
            "default": "device",
            "description": "Device type or kind, for example workstation, laptop, server or network-device."
        },
        {
            "key": "device_tag",
            "label": "Asset tag",
            "type": "text",
            "required": false,
            "description": "Human asset tag such as NB-0142. Required when creating a new asset; duplicate tags are refused with a typed conflict."
        },
        {
            "key": "device_serial",
            "label": "Serial number",
            "type": "text",
            "required": false,
            "description": "Optional hardware serial number. Duplicate serials are refused with a typed conflict."
        },
        {
            "key": "monitoring_provider",
            "label": "Agreed monitoring or management tool",
            "type": "text",
            "required": false,
            "description": "The connector, RMM or management agent agreed with the client. Recorded as evidence only; this workflow never deploys an agent automatically."
        },
        {
            "key": "monitoring_reference",
            "label": "Agreed management reference",
            "type": "text",
            "required": false,
            "description": "Optional site code, agent group or connector reference agreed for this device."
        },
        {
            "key": "assignee_id",
            "label": "Follow-up assignee",
            "type": "user",
            "required": false,
            "description": "Optional active staff user assigned to the follow-up project tasks. Leave empty for unassigned tasks."
        },
        {
            "key": "follow_up_due_date",
            "label": "Follow-up due date",
            "type": "date",
            "required": false,
            "description": "Optional YYYY-MM-DD due date applied to the follow-up project tasks."
        }
    ])
}

fn input_ref(key: &str) -> Value {
    json!({ "$ref": { "from": "inputs", "path": key } })
}

fn node_ref(node: &str, path: &str) -> Value {
    json!({ "$ref": { "node": node, "path": path } })
}

#[allow(clippy::too_many_arguments)]
fn human_task(
    id: &str,
    title: &str,
    instructions: &str,
    due_in: &str,
    expires_in: &str,
    fields: Value,
    required_fields: &[&str],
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
            "fields": fields,
            "checklist": checklist,
            "evidence": {
                "requireNote": true,
                "minAttachments": 0,
                "requiredFields": required_fields
            }
        }
    })
}

fn task_name(id: &str, template: &str) -> Value {
    json!({
        "id": id,
        "node_type": "value.template",
        "params": {
            "template": template,
            "fields": { "tag": node_ref("register_asset", "tag") }
        }
    })
}

fn follow_up_task(
    id: &str,
    name_node: &str,
    description: &str,
    assigned: bool,
    dated: bool,
) -> Value {
    let mut params = json!({
        "projectId": node_ref("create_project", "projectId"),
        "name": node_ref(name_node, "text"),
        "description": description
    });
    if let Some(map) = params.as_object_mut() {
        if assigned {
            map.insert("assigneeId".into(), input_ref("assignee_id"));
        }
        if dated {
            map.insert("dueAt".into(), input_ref("follow_up_due_date"));
        }
    }
    json!({ "id": id, "node_type": "projectTask.create", "params": params })
}

fn edges() -> Value {
    let mut edges = vec![
        json!({ "from": "register_asset", "to": "confirm_asset_task" }),
        json!({ "from": "confirm_asset_task", "to": "monitoring_task" }),
        json!({ "from": "monitoring_task", "to": "label_task" }),
        json!({ "from": "label_task", "to": "credentials_task" }),
        json!({ "from": "credentials_task", "to": "project_name" }),
        json!({ "from": "project_name", "to": "create_project" }),
        json!({ "from": "create_project", "to": "signoff_name" }),
        json!({ "from": "signoff_name", "to": "inventory_name" }),
        json!({ "from": "inventory_name", "to": "verify_name" }),
        json!({ "from": "verify_name", "to": "assignee_missing" }),
        json!({ "from": "assignee_missing", "to": "assignee_branch" }),
        json!({ "from": "assignee_branch", "to": "due_missing_unassigned", "label": "true" }),
        json!({ "from": "assignee_branch", "to": "due_missing_assigned", "label": "false" }),
        json!({ "from": "due_missing_unassigned", "to": "due_branch_unassigned" }),
        json!({ "from": "due_branch_unassigned", "to": "task_signoff_unassigned_nodate", "label": "true" }),
        json!({ "from": "due_branch_unassigned", "to": "task_signoff_unassigned_dated", "label": "false" }),
        json!({ "from": "due_missing_assigned", "to": "due_branch_assigned" }),
        json!({ "from": "due_branch_assigned", "to": "task_signoff_assigned_nodate", "label": "true" }),
        json!({ "from": "due_branch_assigned", "to": "task_signoff_assigned_dated", "label": "false" }),
    ];
    for suffix in [
        "unassigned_nodate",
        "unassigned_dated",
        "assigned_nodate",
        "assigned_dated",
    ] {
        edges.push(json!({
            "from": format!("task_signoff_{suffix}"),
            "to": format!("task_inventory_{suffix}")
        }));
        edges.push(json!({
            "from": format!("task_inventory_{suffix}"),
            "to": format!("task_verify_{suffix}")
        }));
        edges.push(json!({
            "from": format!("task_verify_{suffix}"),
            "to": "stop"
        }));
    }
    Value::Array(edges)
}

pub fn template() -> WorkflowTemplate {
    let inputs = inputs();
    let input_list = inputs.as_array().cloned().unwrap_or_default();
    let mut nodes = vec![
        json!({
            "id": "register_asset",
            "node_type": "asset.create",
            "params": {
                "clientId": { "$ref": { "from": "subject", "path": "client_id" } }
            }
        }),
        human_task(
            "confirm_asset_task",
            "Confirm the asset record",
            "Review the asset record created or linked by this run: name, type, site, tag and serial, linked to the right client. Record any manual correction and reference the asset record. If registering the asset refuses a duplicate tag or serial, resolve that conflict before starting another run.",
            "1d",
            "7d",
            json!([
                {
                    "key": "asset_verified",
                    "label": "Asset record check",
                    "type": "select",
                    "required": true,
                    "options": ["confirmed", "corrected_manually"],
                    "description": "Record whether the asset record was confirmed as created or corrected through the normal asset path."
                },
                {
                    "key": "asset_evidence",
                    "label": "Asset evidence reference",
                    "type": "text",
                    "required": true,
                    "description": "Asset tag, record link or note proving you checked the device record and client link."
                }
            ]),
            &["asset_verified", "asset_evidence"],
            &[
                "Confirm the asset exists on the right client and optional site",
                "Confirm the type, tag and serial are correct",
                "Record the asset record link or tag as evidence"
            ],
        ),
        human_task(
            "monitoring_task",
            "Deploy the agreed monitoring or management agent",
            "Use the agreed management details on this run. If an existing connector or agent surface already reports this device, link or reference its observed record. Otherwise record manual evidence of the deployment (tool, site code, installer reference, link or attachment). This workflow never deploys an agent automatically and never records a deployment that did not happen.",
            "2d",
            "7d",
            json!([
                {
                    "key": "monitoring_state",
                    "label": "Monitoring or management state",
                    "type": "select",
                    "required": true,
                    "options": ["registered_in_connector", "confirmed_manually", "not_applicable"],
                    "description": "How the agreed monitoring or management was confirmed. Choose not_applicable only when the client agreed no agent is needed."
                },
                {
                    "key": "monitoring_reference",
                    "label": "Connector record or manual evidence",
                    "type": "text",
                    "required": true,
                    "description": "Connector device id, observed record link, or manual evidence (name, notes or attachment reference)."
                }
            ]),
            &["monitoring_state", "monitoring_reference"],
            &[
                "Check whether an existing connector or agent already reports this device",
                "Link the observed record or record the deployment evidence manually",
                "Never claim automatic deployment without real evidence"
            ],
        ),
        human_task(
            "label_task",
            "Label the device",
            "Open Print label on the asset page and use the existing label template and print flow (browser print dialog or desktop ZPL), or record the label code assigned to this device. When no default label template, printer or desktop transport is available, record that clear state honestly instead of claiming the label was printed.",
            "2d",
            "7d",
            json!([
                {
                    "key": "label_state",
                    "label": "Label outcome",
                    "type": "select",
                    "required": true,
                    "options": ["printed_browser", "printed_zpl", "label_code_recorded", "not_printed_no_transport", "not_applicable"],
                    "description": "What actually happened with the label. Never choose a printed option unless a print transport completed; record why when it could not print."
                },
                {
                    "key": "label_code",
                    "label": "Label code or template",
                    "type": "text",
                    "required": true,
                    "description": "Label code assigned to the device, or the template name used."
                },
                {
                    "key": "label_evidence",
                    "label": "Label evidence",
                    "type": "text",
                    "required": true,
                    "description": "Print date, printer or transport used, or the clear reason the label was not printed."
                }
            ]),
            &["label_state", "label_code", "label_evidence"],
            &[
                "Use the existing label templates, preview and print flow on the asset",
                "Record the label code assigned or the template used",
                "Record unavailable printer or transport honestly without a fake success"
            ],
        ),
        human_task(
            "credentials_task",
            "Record access and credential checks",
            "Record the access and credential handoff as references to existing vault secret records, document records or password entries. Never paste passwords, API keys, private keys or other secret values into this task, its fields or the completion note. Use the agreed management details to confirm which access was checked.",
            "3d",
            "7d",
            json!([
                {
                    "key": "credential_reference",
                    "label": "Secret or document reference",
                    "type": "text",
                    "required": true,
                    "description": "Vault secret record id or name, or document record id or link. Record references only — never a secret value."
                },
                {
                    "key": "access_checked",
                    "label": "Access check outcome",
                    "type": "select",
                    "required": true,
                    "options": ["references_recorded", "not_applicable"],
                    "description": "Record references for the agreed access, or not_applicable when no credential handoff applies."
                },
                {
                    "key": "credential_evidence",
                    "label": "Access evidence",
                    "type": "text",
                    "required": true,
                    "description": "Where the reference lives and what access was agreed and checked. Never paste secret values."
                }
            ]),
            &["credential_reference", "access_checked", "credential_evidence"],
            &[
                "Record only references or links to existing secret or document records",
                "Confirm the references match the agreed access handoff",
                "Confirm no secret value was copied into the run or timeline"
            ],
        ),
        json!({
            "id": "project_name",
            "node_type": "value.template",
            "params": {
                "template": "Device onboarding — {tag}",
                "fields": { "tag": node_ref("register_asset", "tag") }
            }
        }),
        json!({
            "id": "create_project",
            "node_type": "project.create",
            "params": {
                "clientId": node_ref("register_asset", "clientId"),
                "name": node_ref("project_name", "text"),
                "description": "Follow-up tasks from new-device onboarding: client sign-off, asset inventory reconciliation and backup/monitoring verification.",
                "reuseExisting": true
            }
        }),
        task_name("signoff_name", "Client sign-off for {tag}"),
        task_name("inventory_name", "Reconcile asset inventory for {tag}"),
        task_name("verify_name", "Verify backup and monitoring for {tag}"),
        json!({ "id": "assignee_missing", "node_type": "field.isEmpty", "params": { "field": "inputs.assignee_id" } }),
        json!({ "id": "assignee_branch", "node_type": "flow.branch", "params": { "condition": "assignee_missing" } }),
        json!({ "id": "due_missing_unassigned", "node_type": "field.isEmpty", "params": { "field": "inputs.follow_up_due_date" } }),
        json!({ "id": "due_branch_unassigned", "node_type": "flow.branch", "params": { "condition": "due_missing_unassigned" } }),
        json!({ "id": "due_missing_assigned", "node_type": "field.isEmpty", "params": { "field": "inputs.follow_up_due_date" } }),
        json!({ "id": "due_branch_assigned", "node_type": "flow.branch", "params": { "condition": "due_missing_assigned" } }),
    ];
    let variants = [
        ("unassigned_nodate", false, false),
        ("unassigned_dated", false, true),
        ("assigned_nodate", true, false),
        ("assigned_dated", true, true),
    ];
    for (suffix, assigned, dated) in variants {
        nodes.push(follow_up_task(
            &format!("task_signoff_{suffix}"),
            "signoff_name",
            "Confirm the newly onboarded device with the client contact, including the label, expected management state and any agreed handover notes.",
            assigned,
            dated,
        ));
        nodes.push(follow_up_task(
            &format!("task_inventory_{suffix}"),
            "inventory_name",
            "Reconcile the device record against the client's asset inventory and site documentation, then correct or link any gaps.",
            assigned,
            dated,
        ));
        nodes.push(follow_up_task(
            &format!("task_verify_{suffix}"),
            "verify_name",
            "Verify the agreed backup and monitoring coverage for the device and record the confirmation or follow-up needed.",
            assigned,
            dated,
        ));
    }
    nodes.push(json!({ "id": "stop", "node_type": "flow.stop", "params": {} }));

    WorkflowTemplate {
        key: "new-device-onboarding".into(),
        version: 1,
        name: "New-device onboarding".into(),
        description: "Register a client device through the normal asset path or link an existing asset, then work through an evidence-gated checklist for monitoring, labelling, access references and assigned follow-up tasks. Deterministic and works with AI off.".into(),
        category: "onboarding".into(),
        tags: vec![
            "default".into(),
            "onboarding".into(),
            "asset".into(),
            "device".into(),
            "checklist".into(),
            "human-task".into(),
        ],
        subject_kind: AutomationSubjectKind::Asset,
        trigger_kind: "manual".into(),
        trigger_event: Some("trigger.manual".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: input_list,
        steps: vec![
            "Register the device asset through the normal asset path when starting from a client, or link the existing asset record, refusing duplicate tags and serials".into(),
            "Confirm the asset record, site, type, tag and serial with evidence".into(),
            "Record the agreed monitoring or management agent state from an existing connector record or manual evidence, never claiming an automatic deployment".into(),
            "Label the device through the existing label print flow or record the assigned label code with honest print state and evidence".into(),
            "Record access and credential checks as references to existing secret or document records only".into(),
            "Create assigned follow-up project tasks with due dates for client sign-off, asset inventory reconciliation and backup/monitoring verification".into(),
        ],
        version_notes: "Initial deterministic new-device onboarding template with typed asset registration, evidence-gated human steps, honest manual boundaries and assigned follow-up tasks.".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 4,
            "execution_mode": "deterministic",
            "subject_kinds": ["asset"],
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
    use crate::workflow_tasks::HumanTaskSpec;

    #[test]
    fn template_metadata_and_document_validate() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, "new-device-onboarding");
        assert_eq!(template.version, 1);
        assert_eq!(template.subject_kind, AutomationSubjectKind::Asset);
        assert_eq!(template.trigger_kind, "manual");
        assert_eq!(template.trigger_event.as_deref(), Some("trigger.manual"));
        assert_eq!(template.execution_mode, "deterministic");
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        assert!(template.description.contains("asset"));
        assert!(!template.steps.is_empty());
        assert!(!template.inputs.is_empty());
        assert!(!template.version_notes.trim().is_empty());
    }

    #[test]
    fn document_is_asset_scoped_deterministic_and_idempotent_safe() {
        let doc = WorkflowDocument::parse(&template().document).expect("document validates");
        assert_eq!(doc.subject_kinds, vec![AutomationSubjectKind::Asset]);
        assert!(doc.allow_new_subject);
        assert!(doc.refuses_duplicate_active());
        assert_eq!(doc.effective_execution_mode().as_str(), "deterministic");
        assert!(!doc.uses_ai(), "the default device workflow uses no AI node");
        let input_keys: Vec<&str> = doc.inputs.iter().map(|input| input.key.as_str()).collect();
        for expected in [
            "client_id",
            "existing_asset_id",
            "site_id",
            "device_name",
            "device_type",
            "device_tag",
            "device_serial",
            "assignee_id",
            "follow_up_due_date",
        ] {
            assert!(input_keys.contains(&expected), "missing input {expected}");
        }
    }

    #[test]
    fn required_steps_are_evidence_gated_and_keep_manual_boundaries() {
        let doc = WorkflowDocument::parse(&template().document).expect("document validates");
        let human_tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|node| node.node_type == "human.task")
            .collect();
        assert_eq!(human_tasks.len(), 4, "four required human checkout steps");
        let mut titles = Vec::new();
        for node in human_tasks {
            let spec = HumanTaskSpec::from_params(&node.params)
                .unwrap_or_else(|error| panic!("{} task spec: {error}", node.id));
            assert_eq!(spec.assignee.kind.as_str(), "starter");
            assert!(spec.due_in_secs.is_some(), "{} has a due date", node.id);
            assert!(spec.expires_in_secs > 0, "{} has an expiry", node.id);
            assert!(spec.evidence.require_note, "{} requires a note", node.id);
            assert!(
                !spec.evidence.required_fields.is_empty(),
                "{} requires typed fields",
                node.id
            );
            assert!(!spec.checklist.is_empty(), "{} has a checklist", node.id);
            titles.push(spec.title);
        }
        for expected in [
            "Confirm the asset record",
            "Deploy the agreed monitoring or management agent",
            "Label the device",
            "Record access and credential checks",
        ] {
            assert!(titles.iter().any(|title| title == expected), "missing {expected}");
        }
        let text = template().document.to_string();
        assert!(text.contains("never deploys an agent automatically"));
        assert!(text.contains("Never paste passwords"));
        assert!(text.contains("not_printed_no_transport"));
        assert!(!text.contains("\"node_type\":\"secret.record\""));
    }

    #[test]
    fn registers_the_asset_and_materialises_assigned_follow_up_tasks() {
        let template = template();
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        let types: Vec<&str> = doc.nodes.iter().map(|node| node.node_type.as_str()).collect();
        assert!(types.contains(&"asset.create"));
        assert!(types.contains(&"project.create"));
        assert!(types.contains(&"projectTask.create"));
        assert!(!types.contains(&"secret.record"));
        let project_tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|node| node.node_type == "projectTask.create")
            .collect();
        assert_eq!(project_tasks.len(), 12, "three follow-ups across four assignment branches");
        let mut names = std::collections::BTreeSet::new();
        for node in &project_tasks {
            let name = node.params["name"]["$ref"]["node"]
                .as_str()
                .expect("task name references a template node");
            names.insert(name.to_string());
            let params = node.params.as_object().expect("params");
            let has_assignee = params.contains_key("assigneeId");
            let has_due = params.contains_key("dueAt");
            let id = node.id.as_str();
            assert_eq!(has_assignee, id.contains("assigned") && !id.contains("unassigned"));
            assert_eq!(has_due, id.contains("dated") && !id.contains("nodate"));
        }
        for expected in ["signoff_name", "inventory_name", "verify_name"] {
            assert!(names.contains(expected), "missing follow-up {expected}");
        }
    }
}
