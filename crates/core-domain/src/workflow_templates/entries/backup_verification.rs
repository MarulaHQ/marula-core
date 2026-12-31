//! Default backup verification workflow (issue #414).
//!
//! Scheduled per client. Each run opens the period, asks a person to check
//! backups actually ran and record a typed result with evidence, records that
//! result, then includes the restore check only when the period's cadence
//! says it is due. Works with AI off and never pre-fills a result.

use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::{json, Value};

fn inputs() -> Value {
    json!([
        {
            "key": "responsible_team",
            "label": "Responsible team",
            "type": "text",
            "required": false,
            "default": "operations",
            "description": "Team that owns backup checks for this client."
        },
        {
            "key": "responsible_user_id",
            "label": "Responsible user",
            "type": "user",
            "required": false,
            "description": "Staff user who owns backup checks for this client."
        },
        {
            "key": "backup_sources",
            "label": "Backup sources or labels",
            "type": "text",
            "required": false,
            "default": "Primary backup set",
            "description": "Free-text list of the backup sources or labels this client's check covers."
        },
        {
            "key": "restore_check_every_n",
            "label": "Restore check every N periods",
            "type": "number",
            "required": false,
            "default": 4,
            "description": "Include a restore check every Nth verification period. The default is 4."
        },
        {
            "key": "escalation_assignee_id",
            "label": "Escalation assignee",
            "type": "user",
            "required": false,
            "description": "Staff user assigned to follow-up tickets when a check fails or is missed."
        }
    ])
}

pub fn template() -> WorkflowTemplate {
    let inputs = inputs();
    WorkflowTemplate {
        key: "backup-verification".into(),
        version: 1,
        name: "Backup verification".into(),
        description: "Runs on a per-client schedule, records a typed backup check with evidence, includes a periodic restore check, and opens one follow-up on a failure or missed check. Works with AI off.".into(),
        category: "operations".into(),
        tags: vec![
            "default".into(),
            "backup".into(),
            "verification".into(),
            "schedule".into(),
        ],
        subject_kind: AutomationSubjectKind::Client,
        trigger_kind: "schedule".into(),
        trigger_event: Some("trigger.schedule".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: inputs.as_array().cloned().unwrap_or_default(),
        steps: vec![
            "Open the verification period for the client and decide whether a restore check is due".into(),
            "Check backups ran and record pass, fail or not_verified with notes and evidence".into(),
            "Run a restore check when the period is due and record the restore result".into(),
            "Open one follow-up ticket on a failure or miss and resolve it when a later pass is recorded".into(),
        ],
        version_notes: "Initial default backup verification workflow.".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 1,
            "execution_mode": "deterministic",
            "inputs": inputs,
            "nodes": [
                {
                    "id": "open",
                    "node_type": "backupVerification.open",
                    "params": {}
                },
                {
                    "id": "check_backups",
                    "node_type": "human.task",
                    "params": {
                        "title": "Check backups ran",
                        "instructions": "Confirm the scheduled backup ran for this client's configured backup sources, then record what you actually observed. Choose pass only with real evidence; choose fail when a backup failed or did not run; choose not_verified when you could not verify it. A pass is never pre-filled.",
                        "assignee": { "kind": "any" },
                        "expiresIn": "48h",
                        "onExpiry": "fail",
                        "fields": [
                            {
                                "key": "result",
                                "label": "Verification result",
                                "type": "select",
                                "required": true,
                                "options": ["pass", "fail", "not_verified"],
                                "description": "What you actually observed. Do not choose pass without evidence."
                            },
                            {
                                "key": "backup_scope",
                                "label": "Backup scope checked",
                                "type": "text",
                                "required": true,
                                "description": "Which backup sources or labels you checked."
                            },
                            {
                                "key": "evidence",
                                "label": "Evidence link, attachment reference or date",
                                "type": "text",
                                "required": true,
                                "description": "Where the result can be verified, for example a job link, report name or backup date."
                            }
                        ],
                        "checklist": [
                            "Confirm the backup job ran for the backup sources you checked",
                            "Reference the evidence you used",
                            "Never mark pass without evidence"
                        ],
                        "evidence": {
                            "requireNote": true,
                            "minAttachments": 0,
                            "requiredFields": ["result", "backup_scope", "evidence"]
                        }
                    }
                },
                {
                    "id": "record_verification",
                    "node_type": "backupVerification.record",
                    "params": {
                        "kind": "verification",
                        "result": { "$ref": { "node": "check_backups", "path": "fields.result" } },
                        "notes": { "$ref": { "node": "check_backups", "path": "note" } },
                        "evidence": { "$ref": { "node": "check_backups", "path": "fields.evidence" } },
                        "completedBy": { "$ref": { "node": "check_backups", "path": "completedBy" } },
                        "completedAt": { "$ref": { "node": "check_backups", "path": "completedAt" } },
                        "periodId": { "$ref": { "node": "open", "path": "periodId" } }
                    }
                },
                {
                    "id": "restore_due",
                    "node_type": "field.equals",
                    "params": {
                        "field": "nodes.open.restoreDue",
                        "value": true
                    }
                },
                {
                    "id": "restore_branch",
                    "node_type": "flow.branch",
                    "params": {
                        "condition": "restore_due",
                        "trueLabel": "restore_due",
                        "falseLabel": "skip_restore"
                    }
                },
                {
                    "id": "restore_check",
                    "node_type": "human.task",
                    "params": {
                        "title": "Run restore check",
                        "instructions": "This period is due for a restore check. Restore a backup point for this client, confirm the restored data is usable, and record the source, point and result with evidence. Choose pass only after a real restore; choose fail when the restore failed; choose not_verified when you could not verify it. A pass is never pre-filled.",
                        "assignee": { "kind": "any" },
                        "expiresIn": "48h",
                        "onExpiry": "fail",
                        "fields": [
                            {
                                "key": "result",
                                "label": "Restore result",
                                "type": "select",
                                "required": true,
                                "options": ["pass", "fail", "not_verified"],
                                "description": "What the restore check actually showed. Do not choose pass without evidence."
                            },
                            {
                                "key": "restore_point",
                                "label": "Restore source and point",
                                "type": "text",
                                "required": true,
                                "description": "The backup source, date or version used for the restore."
                            },
                            {
                                "key": "evidence",
                                "label": "Evidence link, attachment reference or date",
                                "type": "text",
                                "required": true,
                                "description": "Where the restore check can be verified."
                            }
                        ],
                        "checklist": [
                            "Restore the selected backup point",
                            "Confirm the restored data is usable",
                            "Reference the evidence you used"
                        ],
                        "evidence": {
                            "requireNote": true,
                            "minAttachments": 0,
                            "requiredFields": ["result", "restore_point", "evidence"]
                        }
                    }
                },
                {
                    "id": "record_restore",
                    "node_type": "backupVerification.record",
                    "params": {
                        "kind": "restore",
                        "result": { "$ref": { "node": "restore_check", "path": "fields.result" } },
                        "notes": { "$ref": { "node": "restore_check", "path": "note" } },
                        "evidence": { "$ref": { "node": "restore_check", "path": "fields.evidence" } },
                        "completedBy": { "$ref": { "node": "restore_check", "path": "completedBy" } },
                        "completedAt": { "$ref": { "node": "restore_check", "path": "completedAt" } },
                        "periodId": { "$ref": { "node": "open", "path": "periodId" } }
                    }
                },
                {
                    "id": "stop",
                    "node_type": "flow.stop",
                    "params": {}
                }
            ],
            "edges": [
                { "from": "open", "to": "check_backups" },
                { "from": "check_backups", "to": "record_verification" },
                { "from": "record_verification", "to": "restore_due" },
                { "from": "restore_due", "to": "restore_branch" },
                { "from": "restore_branch", "to": "restore_check", "label": "restore_due" },
                { "from": "restore_branch", "to": "stop", "label": "skip_restore" },
                { "from": "restore_check", "to": "record_restore" },
                { "from": "record_restore", "to": "stop" }
            ]
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::template;
    use crate::node_registry;
    use crate::workflow_document::WorkflowDocument;
    use crate::workflow_subjects::validate_inputs;
    use crate::workflow_tasks::{
        validate_completion, EvidenceRules, FormField, FormFieldKind, HumanTaskSpec, TaskCompletion,
    };
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    fn doc() -> WorkflowDocument {
        WorkflowDocument::parse(&template().document).expect("template document validates")
    }

    fn node_param<'a>(tpl: &'a Value, id: &str) -> &'a Value {
        &tpl["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == json!(id))
            .expect("node exists")["params"]
    }

    #[test]
    fn metadata_matches_the_default_backup_verification_contract() {
        let tpl = template();
        tpl.validate()
            .expect("template validates against the engine");
        assert_eq!(tpl.key, "backup-verification");
        assert_eq!(tpl.version, 1);
        assert_eq!(
            tpl.subject_kind,
            crate::automations::AutomationSubjectKind::Client
        );
        assert_eq!(tpl.trigger_kind, "schedule");
        assert_eq!(tpl.trigger_event.as_deref(), Some("trigger.schedule"));
        assert_eq!(tpl.execution_mode, "deterministic");
        assert!(tpl.deterministic_fallback.is_none());
        assert!(tpl.ai_requirements.is_empty());
        assert!(tpl.install_by_default);
        assert!(tpl.external_side_effects);
        assert!(!tpl.description.trim().is_empty());
        assert!(!tpl.category.trim().is_empty());
        assert!(!tpl.tags.is_empty());
        assert!(!tpl.steps.is_empty());
        assert!(!tpl.version_notes.trim().is_empty());
    }

    #[test]
    fn inputs_are_optional_with_defaults_so_an_empty_schedule_validates() {
        let tpl = template();
        let parsed = doc();
        assert_eq!(
            serde_json::to_value(&parsed.inputs).unwrap(),
            Value::Array(tpl.inputs.clone()),
            "template metadata and document declare the same inputs"
        );
        let defaults = validate_inputs(&parsed.inputs, Some(&json!({})))
            .expect("an empty schedule input object validates");
        assert_eq!(defaults["restore_check_every_n"], json!(4));
        assert_eq!(defaults["responsible_team"], json!("operations"));
        assert_eq!(defaults["backup_sources"], json!("Primary backup set"));
        assert!(!defaults.contains_key("escalation_assignee_id"));
        assert!(!defaults.contains_key("responsible_user_id"));

        let configured = validate_inputs(
            &parsed.inputs,
            Some(&json!({
                "responsible_team": "Network operations",
                "responsible_user_id": "00000000-0000-4000-8000-000000000031",
                "backup_sources": "Veeam nightly + M365 mailbox",
                "restore_check_every_n": 2,
                "escalation_assignee_id": "00000000-0000-4000-8000-000000000032"
            })),
        )
        .expect("configured schedule inputs validate");
        assert_eq!(configured["restore_check_every_n"], json!(2));
        assert_eq!(
            configured["backup_sources"],
            json!("Veeam nightly + M365 mailbox")
        );

        assert!(
            validate_inputs(&parsed.inputs, Some(&json!({ "unknown": true }))).is_err(),
            "unknown caller-supplied keys are refused"
        );
        assert!(
            validate_inputs(
                &parsed.inputs,
                Some(&json!({ "escalation_assignee_id": "not-a-uuid" }))
            )
            .is_err(),
            "a malformed user id is refused"
        );
    }

    #[test]
    fn every_node_is_executable_and_the_graph_is_a_single_entry_dag() {
        let tpl = template();
        let parsed = doc();
        assert!(!parsed.uses_ai(), "deterministic workflow uses no AI nodes");
        assert_eq!(parsed.effective_execution_mode().as_str(), "deterministic");
        let ids: Vec<&str> = parsed.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "open",
                "check_backups",
                "record_verification",
                "restore_due",
                "restore_branch",
                "restore_check",
                "record_restore",
                "stop"
            ]
        );
        for node in &parsed.nodes {
            let declared = node_registry::get(&node.node_type).expect("node kind exists");
            assert!(declared.executable, "{} must be executable", node.node_type);
            assert_ne!(
                declared.family,
                node_registry::NodeFamily::Trigger,
                "the schedule trigger is the entry, not a node"
            );
        }
        assert_eq!(parsed.nodes[0].node_type, "backupVerification.open");
        assert!(parsed.nodes[0].params.as_object().unwrap().is_empty());
        assert!(parsed.incoming("open").is_empty(), "open is the only entry");
        assert_eq!(parsed.incoming("stop").len(), 2);
        assert!(parsed.outgoing("stop").is_empty());

        let tpl_val = tpl.document;
        assert_eq!(node_param(&tpl_val, "open"), &json!({}));
        assert_eq!(node_param(&tpl_val, "stop"), &json!({}));
    }

    #[test]
    fn human_tasks_require_a_real_result_and_evidence_without_prefilling_pass() {
        let tpl = template();
        for (task_id, extra_field, expect_extra) in [
            ("check_backups", "backup_scope", true),
            ("restore_check", "restore_point", true),
        ] {
            let params = node_param(&tpl.document, task_id);
            let spec = HumanTaskSpec::from_params(params).expect("human task params decode");
            let result = spec
                .fields
                .iter()
                .find(|f| f.key == "result")
                .expect("result field exists");
            assert_eq!(result.kind, FormFieldKind::Select);
            assert!(result.required, "result is required, never optional");
            assert_eq!(result.options, vec!["pass", "fail", "not_verified"]);

            let evidence = spec
                .fields
                .iter()
                .find(|f| f.key == "evidence")
                .expect("evidence field exists");
            assert!(evidence.required);
            assert!(spec.evidence.require_note, "a completion note is required");
            assert_eq!(spec.evidence.min_attachments, 0);
            assert!(
                spec.evidence
                    .required_fields
                    .contains(&"result".to_string()),
                "result must be in evidence.requiredFields"
            );
            assert!(
                spec.evidence
                    .required_fields
                    .contains(&"evidence".to_string()),
                "evidence must be in evidence.requiredFields"
            );
            if expect_extra {
                let extra = spec
                    .fields
                    .iter()
                    .find(|f| f.key == extra_field)
                    .expect("scope/restore point field exists");
                assert!(spec.evidence.required_fields.contains(&extra.key));
                assert!(!extra_field.is_empty());
            }
            assert!(
                params.get("default").is_none() && !params.to_string().contains("prefill"),
                "no result may be pre-filled"
            );
            assert_eq!(spec.expires_on, crate::workflow_tasks::ExpiryAction::Fail);

            let fields: Vec<FormField> = spec.fields.clone();
            let rules: EvidenceRules = spec.evidence.clone();

            // Missing the result select is refused even with a note, evidence
            // and the extra field.
            let mut missing_result = BTreeMap::new();
            missing_result.insert("evidence".to_string(), json!("https://evidence.test/1"));
            missing_result.insert(extra_field.to_string(), json!("primary"));
            assert!(
                validate_completion(
                    &fields,
                    &rules,
                    &TaskCompletion {
                        note: Some("Checked".into()),
                        fields: missing_result,
                        files: vec![],
                    }
                )
                .is_err(),
                "{task_id}: completion without result is refused"
            );

            let mut complete = BTreeMap::new();
            complete.insert("result".to_string(), json!("not_verified"));
            complete.insert("evidence".to_string(), json!("job report 2026-11-01"));
            complete.insert(extra_field.to_string(), json!("primary"));
            validate_completion(
                &fields,
                &rules,
                &TaskCompletion {
                    note: Some("Could not reach the console today".into()),
                    fields: complete.clone(),
                    files: vec![],
                },
            )
            .expect("not_verified with evidence and note completes honestly");

            let mut bad_value = complete.clone();
            bad_value.insert("result".to_string(), json!("skipped"));
            assert!(
                validate_completion(
                    &fields,
                    &rules,
                    &TaskCompletion {
                        note: Some("Checked".into()),
                        fields: bad_value,
                        files: vec![],
                    }
                )
                .is_err(),
                "{task_id}: a result outside pass/fail/not_verified is refused"
            );

            assert!(
                validate_completion(
                    &fields,
                    &rules,
                    &TaskCompletion {
                        note: Some("   ".into()),
                        fields: complete.clone(),
                        files: vec![],
                    }
                )
                .is_err(),
                "{task_id}: a blank completion note is refused"
            );
        }
    }

    #[test]
    fn records_reference_the_task_outputs_and_branch_only_runs_restore_when_due() {
        let tpl = template();
        let parsed = doc();
        let record_verification = node_param(&tpl.document, "record_verification");
        assert_eq!(record_verification["kind"], json!("verification"));
        assert_eq!(
            record_verification["result"],
            json!({ "$ref": { "node": "check_backups", "path": "fields.result" } })
        );
        assert_eq!(
            record_verification["notes"],
            json!({ "$ref": { "node": "check_backups", "path": "note" } })
        );
        assert_eq!(
            record_verification["evidence"],
            json!({ "$ref": { "node": "check_backups", "path": "fields.evidence" } })
        );
        assert_eq!(
            record_verification["completedBy"],
            json!({ "$ref": { "node": "check_backups", "path": "completedBy" } })
        );
        assert_eq!(
            record_verification["completedAt"],
            json!({ "$ref": { "node": "check_backups", "path": "completedAt" } })
        );
        assert_eq!(
            record_verification["periodId"],
            json!({ "$ref": { "node": "open", "path": "periodId" } })
        );

        let condition = node_param(&tpl.document, "restore_due");
        assert_eq!(condition["field"], json!("nodes.open.restoreDue"));
        assert_eq!(condition["value"], json!(true));

        let branch = node_param(&tpl.document, "restore_branch");
        assert_eq!(branch["condition"], json!("restore_due"));
        let true_label = branch["trueLabel"].as_str().expect("trueLabel");
        let false_label = branch["falseLabel"].as_str().expect("falseLabel");
        assert_ne!(true_label, false_label);
        let outgoing: Vec<_> = parsed.outgoing("restore_branch");
        assert_eq!(outgoing.len(), 2);
        let restore_edge = outgoing
            .iter()
            .find(|e| e.label.as_deref() == Some(true_label))
            .expect("trueLabel edge reaches restore_check");
        assert_eq!(restore_edge.to, "restore_check");
        let skip_edge = outgoing
            .iter()
            .find(|e| e.label.as_deref() == Some(false_label))
            .expect("falseLabel edge reaches stop");
        assert_eq!(skip_edge.to, "stop");

        let record_restore = node_param(&tpl.document, "record_restore");
        assert_eq!(record_restore["kind"], json!("restore"));
        assert_eq!(
            record_restore["result"],
            json!({ "$ref": { "node": "restore_check", "path": "fields.result" } })
        );
        assert_eq!(
            record_restore["periodId"],
            json!({ "$ref": { "node": "open", "path": "periodId" } })
        );
        assert_eq!(
            parsed
                .outgoing("restore_check")
                .first()
                .map(|e| e.to.as_str()),
            Some("record_restore")
        );
    }
}
