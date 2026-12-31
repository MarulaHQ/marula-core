use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::json;

pub fn template() -> WorkflowTemplate {
    WorkflowTemplate {
        key: "offboarding".into(),
        version: 1,
        name: "Offboarding".into(),
        description: "Offboard a staff user or a client portal contact with a tracked checklist: disable access, revoke keys and share links, recover devices and hand over open work, with evidence or a waiver for every step.".into(),
        category: "people".into(),
        tags: vec![
            "default".into(),
            "offboarding".into(),
            "people".into(),
            "security".into(),
        ],
        subject_kind: AutomationSubjectKind::User,
        trigger_kind: "manual".into(),
        trigger_event: Some("trigger.manual".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: vec![
            json!({
                "key": "reassign_to_user_id",
                "label": "Reassign open work to",
                "type": "user",
                "required": false,
                "description": "Optional active staff user who receives the person's open tickets and project tasks. Leave empty to record manual handover on the checklist."
            }),
            json!({
                "key": "portal_user_email",
                "label": "Portal user email",
                "type": "text",
                "required": false,
                "description": "For a client subject: email of the portal user to disable. Leave empty to disable the portal user from portal admin and record evidence on the task."
            }),
        ],
        steps: vec![
            "Detect whether the subject is a staff user or a client portal contact".into(),
            "Staff: disable the Marula account through org user management (refuses self and the last active owner or admin)".into(),
            "Staff: revoke API keys owned by the person through API key management".into(),
            "Staff: revoke active share links created by the person".into(),
            "Staff: list owned keys, open tickets, project tasks, tool custody and share links from real records".into(),
            "Staff: reassign open tickets and project tasks when a reassign-to user is supplied".into(),
            "Staff: recover devices and keys, recording returned, outstanding or follow-up items with evidence".into(),
            "Staff: review shared credentials and record revocation or rotation without copying secret values".into(),
            "Staff: hand over open work with record links and outcomes".into(),
            "Staff: complete the final access review checklist".into(),
            "Client portal contact: disable portal access through portal admin when the portal email is supplied, or record the manual disable with evidence".into(),
            "Client portal contact: review portal access, recover client devices or record custody, handle open portal requests and notify the account owner".into(),
            "Client portal contact: complete the final portal offboarding review".into(),
        ],
        version_notes: "Initial default offboarding workflow for staff users and client portal contacts.".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 4,
            "execution_mode": "deterministic",
            "subject_kinds": ["user", "client"],
            "duplicate_policy": "refuse_active",
            "inputs": [
                {
                    "key": "reassign_to_user_id",
                    "label": "Reassign open work to",
                    "type": "user",
                    "required": false,
                    "description": "Optional active staff user who receives the person's open tickets and project tasks. Leave empty to record manual handover on the checklist."
                },
                {
                    "key": "portal_user_email",
                    "label": "Portal user email",
                    "type": "text",
                    "required": false,
                    "description": "For a client subject: email of the portal user to disable. Leave empty to disable the portal user from portal admin and record evidence on the task."
                }
            ],
            "nodes": [
                {
                    "id": "subject_check",
                    "node_type": "field.equals",
                    "params": { "field": "event.subject_kind", "value": "client" }
                },
                {
                    "id": "subject_branch",
                    "node_type": "flow.branch",
                    "params": { "condition": "subject_check", "trueLabel": "client", "falseLabel": "staff" }
                },
                {
                    "id": "client_email_check",
                    "node_type": "field.isEmpty",
                    "params": { "field": "inputs.portal_user_email" }
                },
                {
                    "id": "client_email_branch",
                    "node_type": "flow.branch",
                    "params": { "condition": "client_email_check", "trueLabel": "manual", "falseLabel": "automatic" }
                },
                {
                    "id": "client_disable_portal",
                    "node_type": "portalUser.disable",
                    "params": {
                        "email": { "$ref": { "from": "inputs", "path": "portal_user_email" } }
                    }
                },
                {
                    "id": "client_access_task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Review portal access and disable the portal user",
                        "instructions": "When a portal user email was supplied, the portal user was disabled automatically by the previous step; review portal-visible sessions and access and confirm the disable took effect. Without an email, disable the matching portal user from the client portal admin screen, then record who was disabled and when.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "24h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Disable or confirm the disabled portal user for this client",
                            "Review portal-visible sessions and access for the contact",
                            "Record the disabled portal user and time in the completion note"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "client_devices_task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Return client devices and keys or record custody",
                        "instructions": "List every client device, key or asset held by the contact. Record each item as returned, outstanding or assigned a follow-up with an owner and due date. If no ownership record exists, record a manual checklist note with evidence.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "48h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "List each client device or key held by the contact",
                            "Record each item as returned, outstanding or follow-up assigned",
                            "Attach or note the custody evidence"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "client_open_requests_task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Handle open portal requests and notify the account owner",
                        "instructions": "Review open portal requests, tickets and assignments for the contact. Reassign or close each through the normal write paths, then notify the client account owner and record the outcome.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "48h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Review open portal requests, tickets and assignments",
                            "Reassign or close each item through the normal path",
                            "Notify the client account owner",
                            "Record links and outcomes"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "client_final_review",
                    "node_type": "human.task",
                    "params": {
                        "title": "Final portal offboarding review",
                        "instructions": "Confirm every portal offboarding item is done or waived with a recorded reason. Record the sign-off actor and evidence.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "72h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Confirm portal access is disabled",
                            "Confirm devices and keys are returned or have follow-ups",
                            "Confirm open portal requests are handled and the account owner notified",
                            "Record evidence for every waived or manual item"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "staff_disable",
                    "node_type": "user.disable",
                    "params": {}
                },
                {
                    "id": "staff_revoke_keys",
                    "node_type": "apiKey.revokeOwned",
                    "params": {}
                },
                {
                    "id": "staff_revoke_shares",
                    "node_type": "secret.revokeOwnedShares",
                    "params": {}
                },
                {
                    "id": "staff_inventory",
                    "node_type": "user.offboardingInventory",
                    "params": {}
                },
                {
                    "id": "staff_reassign_check",
                    "node_type": "field.isEmpty",
                    "params": { "field": "inputs.reassign_to_user_id" }
                },
                {
                    "id": "staff_reassign_branch",
                    "node_type": "flow.branch",
                    "params": { "condition": "staff_reassign_check", "trueLabel": "manual", "falseLabel": "automatic" }
                },
                {
                    "id": "staff_reassign",
                    "node_type": "user.reassignOpenWork",
                    "params": {
                        "toUserId": { "$ref": { "from": "inputs", "path": "reassign_to_user_id" } }
                    }
                },
                {
                    "id": "staff_devices_task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Recover devices and keys",
                        "instructions": "Work from the inventory step output: tool checkouts, kits, loans and assets linked to the person. Record each item as returned, outstanding or assigned a follow-up with an owner and due date. Where no ownership link exists, record a manual checklist note with evidence.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "48h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Review tool checkouts, kits, loans and assets linked to the person",
                            "Record each item as returned, outstanding or follow-up assigned",
                            "Record a manual evidence note for items with no ownership link"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "staff_credentials_task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Shared credentials and shares",
                        "instructions": "Review shared vault entries or credential shares the person owned or could access. Record revocation or rotation for each, linking the record or follow-up. Never paste secret values, passwords or key material into this task.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "48h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Review shared vault entries and credential shares the person could access",
                            "Revoke or rotate each shared credential or share link and link the record",
                            "Confirm no secret values are copied into the run",
                            "Record the rotation or revoke evidence"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "staff_open_work_task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Open work handover",
                        "instructions": "Work from the inventory step output: open tickets, project tasks and owned queues assigned to the person. When the reassign-to user input was supplied, open tickets and tasks were reassigned automatically; verify the outcome. Otherwise reassign each through normal write paths or create follow-up tasks with an owner and due date, then record links and outcomes.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "48h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Review open tickets, project tasks and owned items from the inventory step",
                            "Reassign each item or create a follow-up task with an owner and due date",
                            "Record links and outcomes for every item"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                {
                    "id": "staff_final_review",
                    "node_type": "human.task",
                    "params": {
                        "title": "Final access review",
                        "instructions": "Confirm every staff offboarding item is done or waived with a recorded reason, actor and evidence. The run cannot finish until this review and every prior task is complete.",
                        "assignee": { "kind": "starter" },
                        "dueIn": "72h",
                        "expiresIn": "7d",
                        "onExpiry": "fail",
                        "checklist": [
                            "Confirm the account is disabled and sessions are revoked",
                            "Confirm API keys and owned share links are revoked",
                            "Confirm devices and keys are recovered or have follow-ups",
                            "Confirm shared credentials are revoked or rotated",
                            "Confirm open work is reassigned or has follow-ups",
                            "Record evidence for every waived or manual item"
                        ],
                        "evidence": { "requireNote": true }
                    }
                },
                { "id": "done", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "subject_check", "to": "subject_branch" },
                { "from": "subject_branch", "to": "client_email_check", "label": "client" },
                { "from": "subject_branch", "to": "staff_disable", "label": "staff" },

                { "from": "client_email_check", "to": "client_email_branch" },
                { "from": "client_email_branch", "to": "client_disable_portal", "label": "automatic" },
                { "from": "client_email_branch", "to": "client_access_task", "label": "manual" },
                { "from": "client_disable_portal", "to": "client_access_task" },
                { "from": "client_access_task", "to": "client_devices_task" },
                { "from": "client_devices_task", "to": "client_open_requests_task" },
                { "from": "client_open_requests_task", "to": "client_final_review" },
                { "from": "client_final_review", "to": "done" },

                { "from": "staff_disable", "to": "staff_revoke_keys" },
                { "from": "staff_revoke_keys", "to": "staff_revoke_shares" },
                { "from": "staff_revoke_shares", "to": "staff_inventory" },
                { "from": "staff_inventory", "to": "staff_reassign_check" },
                { "from": "staff_reassign_check", "to": "staff_reassign_branch" },
                { "from": "staff_reassign_branch", "to": "staff_reassign", "label": "automatic" },
                { "from": "staff_reassign_branch", "to": "staff_devices_task", "label": "manual" },
                { "from": "staff_reassign", "to": "staff_devices_task" },
                { "from": "staff_devices_task", "to": "staff_credentials_task" },
                { "from": "staff_credentials_task", "to": "staff_open_work_task" },
                { "from": "staff_open_work_task", "to": "staff_final_review" },
                { "from": "staff_final_review", "to": "done" }
            ]
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::{DuplicatePolicy, WorkflowDocument};
    use crate::workflow_sim::simulate;
    use chrono::Utc;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn parsed() -> WorkflowDocument {
        WorkflowDocument::parse(&template().document).expect("offboarding document validates")
    }

    fn inputs(email: Option<&str>, reassign: Option<Uuid>) -> BTreeMap<String, Value> {
        let mut map = BTreeMap::new();
        if let Some(email) = email {
            map.insert("portal_user_email".into(), json!(email));
        }
        if let Some(reassign) = reassign {
            map.insert("reassign_to_user_id".into(), json!(reassign.to_string()));
        }
        map
    }

    #[test]
    fn template_metadata_declares_both_subject_kinds_and_default_install() {
        let t = template();
        assert_eq!(t.key, "offboarding");
        assert_eq!(t.version, 1);
        assert_eq!(t.subject_kind, AutomationSubjectKind::User);
        assert_eq!(t.trigger_kind, "manual");
        assert_eq!(t.trigger_event.as_deref(), Some("trigger.manual"));
        assert_eq!(t.execution_mode, "deterministic");
        assert!(t.install_by_default);
        assert!(t.external_side_effects);
        assert!(t.ai_requirements.is_empty());
        assert_eq!(
            t.subject_kinds(),
            vec![AutomationSubjectKind::User, AutomationSubjectKind::Client]
        );
        t.validate().expect("template validates against the engine");
        let doc = parsed();
        assert_eq!(
            doc.subject_kinds,
            vec![AutomationSubjectKind::User, AutomationSubjectKind::Client]
        );
        assert_eq!(doc.duplicate_policy, DuplicatePolicy::RefuseActive);
        assert!(!doc.allow_new_subject);
        assert!(!doc.uses_ai());
        assert!(doc.accepts_subject_kind(AutomationSubjectKind::User, AutomationSubjectKind::User));
        assert!(
            doc.accepts_subject_kind(AutomationSubjectKind::User, AutomationSubjectKind::Client)
        );
        assert!(
            !doc.accepts_subject_kind(AutomationSubjectKind::User, AutomationSubjectKind::Ticket)
        );
    }

    #[test]
    fn staff_simulation_renders_the_staff_step_set_and_input_branches() {
        let doc = parsed();
        let target = Uuid::now_v7();
        let reassign = Uuid::now_v7();
        let mut event = json!({
            "subject_kind": "user",
            "subject_id": target,
            "inputs": { "reassign_to_user_id": reassign }
        });
        let subject = json!({ "id": target, "user_id": target, "email": "leaver@example.test" });
        let with_reassign = simulate(
            &doc,
            &event,
            &subject,
            &inputs(None, Some(reassign)),
            false,
            Utc::now(),
        );
        let ids: Vec<&str> = with_reassign
            .steps
            .iter()
            .map(|s| s.node_id.as_str())
            .collect();
        for expected in [
            "staff_disable",
            "staff_revoke_keys",
            "staff_revoke_shares",
            "staff_inventory",
            "staff_reassign",
            "staff_devices_task",
            "staff_credentials_task",
            "staff_open_work_task",
            "staff_final_review",
            "done",
        ] {
            assert!(ids.contains(&expected), "missing staff step {expected}");
        }
        assert!(!ids.contains(&"client_disable_portal"));
        assert!(!ids.iter().any(|id| id.starts_with("client_")));
        assert_eq!(with_reassign.human_tasks.len(), 4);
        assert!(!with_reassign.uses_ai);
        assert_eq!(with_reassign.mode, "deterministic");

        // Absent reassign target takes the manual branch and never resolves
        // the missing input on the automatic reassign node.
        event["inputs"] = json!({});
        let no_reassign = simulate(
            &doc,
            &event,
            &subject,
            &inputs(None, None),
            false,
            Utc::now(),
        );
        let ids: Vec<&str> = no_reassign
            .steps
            .iter()
            .map(|s| s.node_id.as_str())
            .collect();
        assert!(ids.contains(&"staff_devices_task"));
        assert!(!ids.contains(&"staff_reassign"));
        assert_eq!(no_reassign.human_tasks.len(), 4);
    }

    #[test]
    fn client_simulation_renders_the_portal_step_set_with_automatic_or_manual_disable() {
        let doc = parsed();
        let client = Uuid::now_v7();
        let event = json!({
            "subject_kind": "client",
            "subject_id": client,
            "inputs": {}
        });
        let subject = json!({ "id": client, "client_id": client, "name": "Acme" });
        let with_email = simulate(
            &doc,
            &event,
            &subject,
            &inputs(Some("contact@acme.test"), None),
            false,
            Utc::now(),
        );
        let ids: Vec<&str> = with_email
            .steps
            .iter()
            .map(|s| s.node_id.as_str())
            .collect();
        for expected in [
            "client_disable_portal",
            "client_access_task",
            "client_devices_task",
            "client_open_requests_task",
            "client_final_review",
            "done",
        ] {
            assert!(ids.contains(&expected), "missing client step {expected}");
        }
        assert!(!ids.iter().any(|id| id.starts_with("staff_")));
        assert_eq!(with_email.human_tasks.len(), 4);

        let without_email = simulate(
            &doc,
            &event,
            &subject,
            &inputs(None, None),
            false,
            Utc::now(),
        );
        let ids: Vec<&str> = without_email
            .steps
            .iter()
            .map(|s| s.node_id.as_str())
            .collect();
        assert!(ids.contains(&"client_access_task"));
        assert!(!ids.contains(&"client_disable_portal"));
        assert_eq!(without_email.human_tasks.len(), 4);
    }

    #[test]
    fn every_human_task_carries_checklist_evidence_owner_and_due_date() {
        let doc = parsed();
        let tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|n| n.node_type == "human.task")
            .collect();
        assert_eq!(tasks.len(), 8);
        for node in tasks {
            let spec = crate::workflow_tasks::HumanTaskSpec::from_params(&node.params)
                .unwrap_or_else(|e| panic!("{} invalid human.task: {e}", node.id));
            assert!(!spec.checklist.is_empty(), "{} checklist", node.id);
            assert!(spec.evidence.require_note, "{} require note", node.id);
            assert!(spec.due_in_secs.is_some(), "{} due date", node.id);
            assert_eq!(spec.assignee.kind.as_str(), "starter");
        }
    }
}
