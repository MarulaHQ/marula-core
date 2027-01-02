use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::{json, Value};

fn input_defs() -> Value {
    json!([
        {
            "key": "employee_name",
            "label": "New hire name",
            "type": "text",
            "required": false,
            "description": "Name shown on the new Marula account and invitation. Required when no existing user subject is supplied."
        },
        {
            "key": "employee_email",
            "label": "Work email",
            "type": "text",
            "required": false,
            "description": "Work email for the invitation. Required when no existing user subject is supplied; a duplicate email refuses before anything is created."
        },
        {
            "key": "role",
            "label": "Primary role",
            "type": "text",
            "required": false,
            "description": "Builtin org role preset assigned at invite: owner, admin, dispatcher, senior_tech, technician, bookkeeper, auditor or read_only. Validated with the same rules as the team invite surface."
        },
        {
            "key": "additional_roles",
            "label": "Additional roles",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Optional comma or newline separated additional builtin role presets assigned at invite."
        },
        {
            "key": "start_date",
            "label": "Start date",
            "type": "date",
            "required": false,
            "description": "Planned start date for the new hire (YYYY-MM-DD)."
        },
        {
            "key": "manager_user_id",
            "label": "Manager or owner",
            "type": "user",
            "required": false,
            "description": "Active staff user responsible for onboarding and the final review. When omitted the run starter owns every step."
        },
        {
            "key": "equipment_notes",
            "label": "Equipment notes",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Optional notes about tools, kits, devices or loans to prepare for the new hire."
        },
        {
            "key": "licence_notes",
            "label": "Licence notes",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Optional notes about required software licences and accounts."
        },
        {
            "key": "required_training",
            "label": "Required training and policies",
            "type": "long_text",
            "required": false,
            "default": "",
            "description": "Optional list of required reading, training or policy acknowledgements for the new hire."
        }
    ])
}

fn manager_ref() -> Value {
    json!({ "$ref": { "from": "inputs", "path": "manager_user_id" } })
}

fn template_ref(node: &str) -> Value {
    json!({ "$ref": { "node": node, "path": "text" } })
}

fn status_node(id: &str) -> Value {
    json!({ "id": id, "node_type": "user.onboardingStatus", "params": {} })
}

#[allow(clippy::too_many_arguments)]
fn human_task(
    id: &str,
    title: &str,
    instructions: Value,
    assignee: Value,
    due_in: &str,
    expires_in: &str,
    fields: Value,
    checklist: &[&str],
    required_fields: &[&str],
) -> Value {
    let evidence = if required_fields.is_empty() {
        json!({ "requireNote": true })
    } else {
        json!({ "requireNote": true, "requiredFields": required_fields })
    };
    json!({
        "id": id,
        "node_type": "human.task",
        "params": {
            "title": title,
            "instructions": instructions,
            "assignee": assignee,
            "dueIn": due_in,
            "expiresIn": expires_in,
            "onExpiry": "fail",
            "fields": fields,
            "checklist": checklist,
            "evidence": evidence
        }
    })
}

fn branch_nodes(prefix: &str, assignee: Value) -> Vec<Value> {
    vec![
        human_task(
            &format!("{prefix}_account_role_task"),
            "Confirm account and role",
            json!("Review the invited Marula user and the role(s) recorded on this run. The start action created the user inactive through the normal invitation flow and queued the invite email; never set or share a password. Confirm the person has accepted the invitation and is active before completing this step. If onboarding must continue before acceptance, waive this step with a reason instead of pretending the account is active. Record who requested which role for review."),
            assignee.clone(),
            "1d",
            "7d",
            json!([]),
            &[
                "Confirm the invited user and requested role(s) on the run",
                "Confirm the invite email state and whether the person has accepted",
                "Wait until the account is active, or record a waiver with a reason",
                "Record who requested which role for review",
            ],
            &[],
        ),
        status_node(&format!("{prefix}_account_status")),
        human_task(
            &format!("{prefix}_idp_account_task"),
            "Set up identity-provider account",
            json!("Create or confirm the new hire's identity-provider account outside Marula and record the provider, username or UPN and completion date. Do not claim Marula called the identity provider; no external provisioning runs here. If an existing connector connection models the provider, record its reference in the note. Never paste passwords, recovery codes or secret values."),
            assignee.clone(),
            "2d",
            "14d",
            json!([
                {
                    "key": "provider",
                    "label": "Identity provider",
                    "type": "text",
                    "required": true,
                    "description": "Provider or directory that holds the identity."
                },
                {
                    "key": "username",
                    "label": "Username or UPN",
                    "type": "text",
                    "required": true,
                    "description": "Username, UPN or reference for the identity-provider account."
                },
                {
                    "key": "completed_on",
                    "label": "Completed on",
                    "type": "date",
                    "required": true,
                    "description": "Date the identity-provider account was confirmed."
                },
                {
                    "key": "connection_reference",
                    "label": "Connection or reference",
                    "type": "text",
                    "required": false,
                    "description": "Optional existing connector connection id or other reference."
                }
            ]),
            &[
                "Create or confirm the identity-provider account outside Marula",
                "Record the provider, username or UPN and completion date",
                "Link an existing connector connection when one exists",
                "Confirm no secret values are copied into the run",
            ],
            &["provider", "username", "completed_on"],
        ),
        human_task(
            &format!("{prefix}_licences_task"),
            "Record required licences",
            template_ref("licences_instructions"),
            assignee.clone(),
            "3d",
            "14d",
            json!([
                {
                    "key": "licence_records",
                    "label": "Licence records",
                    "type": "long_text",
                    "required": true,
                    "description": "One line per licence: name, reference or assignment, owner and due date."
                }
            ]),
            &[
                "Assign or record each required software licence from the run notes and checklist",
                "Record the reference, owner and due date for each licence",
                "Attach licence or assignment evidence where available",
                "Confirm no licence keys or passwords are copied into the run",
            ],
            &["licence_records"],
        ),
        human_task(
            &format!("{prefix}_equipment_task"),
            "Allocate or record equipment",
            template_ref("equipment_instructions"),
            assignee.clone(),
            "5d",
            "14d",
            json!([
                {
                    "key": "equipment_record",
                    "label": "Linked equipment record",
                    "type": "record",
                    "required": false,
                    "description": "Existing asset, stock item, tool kit or loan record when one models the item."
                },
                {
                    "key": "equipment_handover",
                    "label": "Equipment handover",
                    "type": "long_text",
                    "required": true,
                    "description": "What was allocated or handed over, record links, owner and return due date."
                },
                {
                    "key": "return_due_on",
                    "label": "Return due on",
                    "type": "date",
                    "required": false,
                    "description": "Optional date any allocated item is due back."
                }
            ]),
            &[
                "Allocate tracked tools, kits, devices or loans through the existing stock and asset records where they exist",
                "Link the real record ids and record manual handover when no record exists",
                "Record the owner and any return due date",
                "Confirm no access codes or secret values are copied into the run",
            ],
            &["equipment_handover"],
        ),
        status_node(&format!("{prefix}_equipment_status")),
        human_task(
            &format!("{prefix}_training_signoff_task"),
            "Complete training and policy sign-off",
            template_ref("training_instructions"),
            assignee.clone(),
            "7d",
            "21d",
            json!([
                {
                    "key": "training_record",
                    "label": "Linked document or sign-off record",
                    "type": "record",
                    "required": false,
                    "description": "Existing document, KB article or sign-off record when one models the requirement."
                },
                {
                    "key": "acknowledged_by",
                    "label": "Acknowledged by",
                    "type": "text",
                    "required": true,
                    "description": "Person who completed the training or acknowledged the policy."
                },
                {
                    "key": "acknowledged_on",
                    "label": "Acknowledged on",
                    "type": "date",
                    "required": true,
                    "description": "Date the acknowledgement was recorded."
                },
                {
                    "key": "training_summary",
                    "label": "Training summary",
                    "type": "long_text",
                    "required": true,
                    "description": "What was completed, linked or attached as evidence."
                }
            ]),
            &[
                "Complete each required reading, training or policy acknowledgement",
                "Link existing documents, KB articles or sign-off records where available",
                "Attach the signed acknowledgement or other evidence when one exists",
                "Record who acknowledged it and when",
            ],
            &["acknowledged_by", "acknowledged_on", "training_summary"],
        ),
        human_task(
            &format!("{prefix}_final_review_task"),
            "Final onboarding review",
            json!("Confirm every required onboarding step is completed or waived with a recorded reason and actor. Review the invite acceptance state, identity-provider record, licences, equipment links and training evidence on the run. Completing this task records who confirmed the onboarding and when."),
            assignee,
            "10d",
            "30d",
            json!([
                {
                    "key": "all_steps_confirmed",
                    "label": "All required steps confirmed",
                    "type": "checkbox",
                    "required": true,
                    "description": "Every required step is done or waived with a recorded reason."
                },
                {
                    "key": "outstanding_items",
                    "label": "Outstanding or waived items",
                    "type": "long_text",
                    "required": false,
                    "description": "Optional summary of gaps, waivers and follow-ups."
                }
            ]),
            &[
                "Confirm account and role, identity provider, licences, equipment and training steps are done or waived",
                "Check that every waiver records a reason and actor",
                "Confirm real links and evidence are recorded",
                "Record the final confirmation in the completion note",
            ],
            &["all_steps_confirmed"],
        ),
    ]
}

fn branch_edges(prefix: &str, from: &str) -> Vec<Value> {
    let ids = [
        format!("{prefix}_account_role_task"),
        format!("{prefix}_account_status"),
        format!("{prefix}_idp_account_task"),
        format!("{prefix}_licences_task"),
        format!("{prefix}_equipment_task"),
        format!("{prefix}_equipment_status"),
        format!("{prefix}_training_signoff_task"),
        format!("{prefix}_final_review_task"),
    ];
    let mut edges = Vec::with_capacity(ids.len() + 1);
    edges.push(json!({ "from": from, "to": ids[0], "label": prefix }));
    for pair in ids.windows(2) {
        edges.push(json!({ "from": pair[0], "to": pair[1] }));
    }
    edges.push(json!({ "from": ids[ids.len() - 1], "to": "done" }));
    edges
}

pub fn template() -> WorkflowTemplate {
    let inputs = input_defs();
    let input_list = inputs.as_array().cloned().unwrap_or_default();
    let starter_assignee = json!({ "kind": "starter" });
    let manager_assignee = json!({ "kind": "user", "userId": manager_ref() });

    let mut nodes = vec![
        status_node("invite_status"),
        json!({
            "id": "licences_instructions",
            "node_type": "value.template",
            "params": {
                "template": "Licences for the new hire. Notes recorded when the run started: {licence_notes}\n\nAssign or record each required software licence through the existing product paths. Record one licence per line with its name, reference or assignment, owner and due date. There is no licence procurement integration. Never copy licence keys, passwords or other secret values onto the run or into a note; record the reference only. Attach evidence when available.",
                "fields": {
                    "licence_notes": { "$ref": { "from": "inputs", "path": "licence_notes" } }
                }
            }
        }),
        json!({
            "id": "equipment_instructions",
            "node_type": "value.template",
            "params": {
                "template": "Equipment for the new hire. Notes recorded when the run started: {equipment_notes}\n\nAllocate or check out tracked tools, kits, devices or loans from the existing stock, tool, asset or loan records where they exist, or record a manual equipment handover. Link the real record ids in the task fields or note. Record a due date and owner for any item that must be returned. Never copy secret values, access codes or credentials onto the run.",
                "fields": {
                    "equipment_notes": { "$ref": { "from": "inputs", "path": "equipment_notes" } }
                }
            }
        }),
        json!({
            "id": "training_instructions",
            "node_type": "value.template",
            "params": {
                "template": "Required training and policy sign-off for the new hire: {required_training}\n\nTrack each required reading, training course or policy acknowledgement as evidence on this task. Link existing documents, KB articles or sign-off records where available, attach the signed acknowledgement when one exists, and record who acknowledged and when. Do not build a separate training system or paste secrets.",
                "fields": {
                    "required_training": { "$ref": { "from": "inputs", "path": "required_training" } }
                }
            }
        }),
        json!({
            "id": "manager_missing",
            "node_type": "field.isEmpty",
            "params": { "field": "inputs.manager_user_id" }
        }),
        json!({
            "id": "manager_branch",
            "node_type": "flow.branch",
            "params": {
                "condition": "manager_missing",
                "trueLabel": "starter",
                "falseLabel": "manager"
            }
        }),
    ];
    nodes.extend(branch_nodes("starter", starter_assignee));
    nodes.extend(branch_nodes("manager", manager_assignee));
    nodes.push(json!({ "id": "done", "node_type": "flow.stop", "params": {} }));

    let mut edges = vec![
        json!({ "from": "invite_status", "to": "licences_instructions" }),
        json!({ "from": "licences_instructions", "to": "equipment_instructions" }),
        json!({ "from": "equipment_instructions", "to": "training_instructions" }),
        json!({ "from": "training_instructions", "to": "manager_missing" }),
        json!({ "from": "manager_missing", "to": "manager_branch" }),
    ];
    edges.extend(branch_edges("starter", "manager_branch"));
    edges.extend(branch_edges("manager", "manager_branch"));

    WorkflowTemplate {
        key: "new-hire-onboarding".into(),
        version: 1,
        name: "New-hire onboarding".into(),
        description: "Onboard a new hire with a tracked checklist: invite the Marula user inactive with validated roles, record invite acceptance, identity-provider access, licences, equipment and training or policy sign-off, and finish with a manager review. Every required step carries an owner, due date and evidence or a recorded waiver.".into(),
        category: "people".into(),
        tags: vec![
            "default".into(),
            "onboarding".into(),
            "new-hire".into(),
            "people".into(),
            "human-task".into(),
        ],
        subject_kind: AutomationSubjectKind::User,
        trigger_kind: "manual".into(),
        trigger_event: Some("trigger.manual".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: input_list,
        steps: vec![
            "Start action: validate email and role(s), invite the new hire through the normal inactive-user invitation path, queue the invitation email and link the user to the run".into(),
            "Confirm account and role: verify invite acceptance and account activation, and record who requested which role".into(),
            "Set up identity-provider account manually with provider, username or UPN and completion date evidence; link an existing connection when one exists".into(),
            "Record required software licences with reference, owner and due date evidence".into(),
            "Allocate or record equipment using existing tools, kits, assets or loan records where they exist, or manual handover evidence".into(),
            "Complete required training and policy sign-off, linking existing documents, KB articles or sign-off records and attaching acknowledgement evidence".into(),
            "Final review by the manager or owner confirming every required step is done or waived".into(),
        ],
        version_notes: "Initial deterministic new-hire onboarding template with invite-only account creation, evidence-gated human steps and manager/owner ownership.".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 4,
            "execution_mode": "deterministic",
            "subject_kinds": ["user"],
            "duplicate_policy": "refuse_active",
            "allow_new_subject": true,
            "inputs": inputs,
            "nodes": nodes,
            "edges": edges
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::{DuplicatePolicy, WorkflowDocument};
    use crate::workflow_sim::simulate;
    use chrono::Utc;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn parsed() -> WorkflowDocument {
        WorkflowDocument::parse(&template().document).expect("new-hire document validates")
    }

    fn inputs(manager: Option<Uuid>) -> BTreeMap<String, Value> {
        let mut map = BTreeMap::new();
        map.insert("employee_name".into(), json!("Ada Newhire"));
        map.insert("employee_email".into(), json!("ada@example.test"));
        map.insert("role".into(), json!("technician"));
        map.insert("additional_roles".into(), json!("senior_tech"));
        map.insert("licence_notes".into(), json!("Microsoft 365 E3"));
        map.insert("equipment_notes".into(), json!("Laptop and toolbox"));
        map.insert("required_training".into(), json!("Security policy"));
        if let Some(manager) = manager {
            map.insert("manager_user_id".into(), json!(manager.to_string()));
        }
        map
    }

    fn simulation(manager: Option<Uuid>) -> (Vec<String>, Value) {
        let doc = parsed();
        let target = Uuid::now_v7();
        let event = json!({
            "subject_kind": "user",
            "subject_id": target,
            "inputs": inputs(manager)
        });
        let subject = json!({
            "id": target,
            "user_id": target,
            "display_name": "Ada Newhire",
            "email": "ada@example.test",
            "is_active": false
        });
        let out = simulate(&doc, &event, &subject, &inputs(manager), false, Utc::now());
        let ids = out.steps.iter().map(|s| s.node_id.clone()).collect();
        (ids, serde_json::to_value(out).expect("simulation serialises"))
    }

    #[test]
    fn template_metadata_declares_default_user_install_and_deterministic_mode() {
        let t = template();
        assert_eq!(t.key, "new-hire-onboarding");
        assert_eq!(t.version, 1);
        assert_eq!(t.subject_kind, AutomationSubjectKind::User);
        assert_eq!(t.trigger_kind, "manual");
        assert_eq!(t.trigger_event.as_deref(), Some("trigger.manual"));
        assert_eq!(t.execution_mode, "deterministic");
        assert!(t.install_by_default);
        assert!(t.external_side_effects);
        assert!(t.ai_requirements.is_empty());
        t.validate().expect("template validates against the engine");
        let doc = parsed();
        assert_eq!(doc.subject_kinds, vec![AutomationSubjectKind::User]);
        assert_eq!(doc.duplicate_policy, DuplicatePolicy::RefuseActive);
        assert!(doc.allow_new_subject);
        assert!(!doc.uses_ai());
        let keys: Vec<&str> = doc.inputs.iter().map(|i| i.key.as_str()).collect();
        for expected in [
            "employee_name",
            "employee_email",
            "role",
            "additional_roles",
            "start_date",
            "manager_user_id",
            "equipment_notes",
            "licence_notes",
            "required_training",
        ] {
            assert!(keys.contains(&expected), "missing input {expected}");
        }
    }

    #[test]
    fn starter_and_manager_simulations_render_the_full_step_set() {
        let (starter_ids, starter) = simulation(None);
        for expected in [
            "invite_status",
            "starter_account_role_task",
            "starter_account_status",
            "starter_idp_account_task",
            "starter_licences_task",
            "starter_equipment_task",
            "starter_equipment_status",
            "starter_training_signoff_task",
            "starter_final_review_task",
            "done",
        ] {
            assert!(starter_ids.iter().any(|id| id == expected), "missing {expected}");
        }
        assert!(!starter_ids.iter().any(|id| {
            id.starts_with("manager_account")
                || id.starts_with("manager_idp")
                || id.starts_with("manager_licences")
                || id.starts_with("manager_equipment")
                || id.starts_with("manager_training")
                || id.starts_with("manager_final")
        }));
        assert_eq!(starter["human_tasks"].as_array().map(Vec::len), Some(6));
        assert_eq!(starter["uses_ai"], json!(false));
        assert_eq!(starter["mode"], json!("deterministic"));
        assert_eq!(starter["human_tasks"][0]["assignee"]["kind"], json!("starter"));

        let manager = Uuid::now_v7();
        let (manager_ids, with_manager) = simulation(Some(manager));
        for expected in [
            "manager_account_role_task",
            "manager_account_status",
            "manager_idp_account_task",
            "manager_licences_task",
            "manager_equipment_task",
            "manager_equipment_status",
            "manager_training_signoff_task",
            "manager_final_review_task",
            "done",
        ] {
            assert!(
                manager_ids.iter().any(|id| id == expected),
                "missing {expected}"
            );
        }
        assert!(!manager_ids.iter().any(|id| id.starts_with("starter_")));
        assert_eq!(with_manager["human_tasks"].as_array().map(Vec::len), Some(6));
        for task in with_manager["human_tasks"].as_array().unwrap() {
            assert_eq!(task["assignee"]["kind"], json!("user"));
            assert_eq!(task["assignee"]["userId"], json!(manager.to_string()));
        }
    }

    #[test]
    fn every_human_task_carries_checklist_evidence_due_date_and_fields() {
        let doc = parsed();
        let tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|n| n.node_type == "human.task")
            .collect();
        assert_eq!(tasks.len(), 12, "six steps on each ownership branch");
        for node in tasks {
            assert!(
                !node.params["checklist"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .is_empty(),
                "{} checklist",
                node.id
            );
            assert_eq!(node.params["evidence"]["requireNote"], json!(true), "{}", node.id);
            assert!(node.params["dueIn"].is_string(), "{} due date", node.id);
            assert!(node.params["expiresIn"].is_string(), "{} expiry", node.id);
            assert_eq!(node.params["onExpiry"], json!("fail"), "{}", node.id);
            let fields = node.params["fields"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let field_keys: Vec<&str> = fields
                .iter()
                .filter_map(|f| f.get("key").and_then(Value::as_str))
                .collect();
            if let Some(required) =
                node.params["evidence"]["requiredFields"].as_array()
            {
                for key in required {
                    let key = key.as_str().unwrap();
                    assert!(
                        field_keys.contains(&key),
                        "{} requires undeclared field {key}",
                        node.id
                    );
                }
            }
        }
    }

    #[test]
    fn document_uses_status_reads_and_never_references_ai_or_secret_values() {
        let template = template();
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        let types: Vec<&str> = doc.nodes.iter().map(|n| n.node_type.as_str()).collect();
        for expected in [
            "user.onboardingStatus",
            "human.task",
            "value.template",
            "field.isEmpty",
            "flow.branch",
            "flow.stop",
        ] {
            assert!(types.contains(&expected), "missing node type {expected}");
        }
        assert!(!doc.uses_ai());
        let text = template.document.to_string();
        assert!(!text.contains("password_hash"));
        assert!(!text.contains("setup_token"));
        assert!(!text.contains("token_hash"));
    }
}
