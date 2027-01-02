//! Default patch-window preparation workflow (issue #416).
//!
//! Scheduled per client with the engine's typed cadence, plus manual starts
//! for ad-hoc windows. The schedule slot opens the prep run; the optional
//! lead time sets how far ahead of the patch window the run starts. Every
//! prep step is a required human task with evidence or a recorded waiver,
//! and the outcome is stored per client for audit. Works with AI off.

use crate::automations::AutomationSubjectKind;
use crate::patch_window::PATCH_WINDOW_TEMPLATE_KEY;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::{json, Value};

fn inputs() -> Value {
    json!([
        {
            "key": "lead_time_hours",
            "label": "Lead time before the window (hours)",
            "type": "number",
            "required": false,
            "default": 72,
            "description": "Hours between the schedule slot (or manual start) and the start of the patch window. Zero opens the window at the slot."
        },
        {
            "key": "duration_hours",
            "label": "Window duration (hours)",
            "type": "number",
            "required": false,
            "default": 2,
            "description": "Length of the patch window when no explicit end is supplied."
        },
        {
            "key": "window_start",
            "label": "Ad-hoc window start",
            "type": "text",
            "required": false,
            "description": "Manual start only: RFC 3339 instant or local date/datetime in the timezone. Leave empty on a scheduled run to use the lead time from the schedule slot."
        },
        {
            "key": "window_end",
            "label": "Ad-hoc window end",
            "type": "text",
            "required": false,
            "description": "Optional manual window end as RFC 3339 or local date/datetime. Defaults to the start plus the duration."
        },
        {
            "key": "timezone",
            "label": "Window timezone",
            "type": "text",
            "required": false,
            "description": "IANA timezone for the window display and local date inputs. Defaults to the schedule timezone, then the organisation timezone."
        },
        {
            "key": "scope",
            "label": "Sites or scope",
            "type": "text",
            "required": false,
            "default": "Client-wide patch window",
            "description": "What the patch window covers, for example the sites, device groups or applications named in the client notice."
        },
        {
            "key": "site_ids",
            "label": "Site IDs",
            "type": "text",
            "required": false,
            "description": "Optional comma-separated site UUIDs that belong to this client and scope this window."
        },
        {
            "key": "responsible_user_id",
            "label": "Responsible technician",
            "type": "user",
            "required": false,
            "description": "Active staff user who owns the pre-window work and receives the lined-up project tasks when set."
        },
        {
            "key": "responsible_team",
            "label": "Responsible team",
            "type": "text",
            "required": false,
            "default": "operations",
            "description": "Team label recorded on the window and linked with the pre-window work."
        },
        {
            "key": "notify_contact_ids",
            "label": "Notify contact IDs",
            "type": "text",
            "required": false,
            "description": "Optional comma-separated client contact UUIDs to notify. Leave empty to notify every client contact with an email address."
        },
        {
            "key": "notify_emails",
            "label": "Extra notice emails",
            "type": "text",
            "required": false,
            "description": "Optional comma or newline separated email addresses to add to the client notice recipients."
        },
        {
            "key": "maintenance_note",
            "label": "Maintenance or blackout note",
            "type": "long_text",
            "required": false,
            "description": "Known maintenance periods, blackout dates or notes included with the window and client notice."
        },
        {
            "key": "send_notice",
            "label": "Send client notice",
            "type": "boolean",
            "required": false,
            "default": true,
            "description": "When true, queue the patch window notice to the selected contacts through the normal outbound email stack. Without a configured transport the state is recorded as held."
        },
        {
            "key": "followup_on_incomplete",
            "label": "Create follow-up work for an incomplete window",
            "type": "boolean",
            "required": false,
            "default": true,
            "description": "When true, a blocked or cancelled outcome opens a follow-up project task for the responsible technician or team."
        },
        {
            "key": "window_key",
            "label": "Window key",
            "type": "text",
            "required": false,
            "description": "Optional stable key for this window. Defaults to the schedule slot or window start in the window timezone."
        }
    ])
}

fn node_ref(node: &str, path: &str) -> Value {
    json!({ "$ref": { "node": node, "path": path } })
}

fn human_task(id: &str, title: &str, instructions: Value, due_at: Value, fields: Value) -> Value {
    json!({
        "id": id,
        "node_type": "human.task",
        "params": {
            "title": title,
            "instructions": instructions,
            "assignee": { "kind": "starter" },
            "dueAt": due_at,
            "expiresIn": "30d",
            "onExpiry": "fail",
            "fields": fields,
            "checklist": [
                "Review the records the run linked for this step",
                "Record what you checked, did or found",
                "Do not record a result you cannot evidence"
            ],
            "evidence": {
                "requireNote": true,
                "minAttachments": 0,
                "requiredFields": []
            }
        }
    })
}

fn with_required_fields(mut task: Value, fields: &[&str]) -> Value {
    if let Some(params) = task.get_mut("params") {
        if let Some(evidence) = params.get_mut("evidence") {
            evidence["requiredFields"] = json!(fields);
        }
    }
    task
}

fn nodes() -> Value {
    let confirm_task = with_required_fields(
        human_task(
            "confirm_window",
            "Confirm the patch window schedule",
            node_ref("window_brief", "text"),
            node_ref("open_window", "workDueAt"),
            json!([
                {
                    "key": "schedule_confirmed",
                    "label": "Schedule and window confirmed",
                    "type": "checkbox",
                    "required": true,
                    "description": "Confirm the proposed window, scope and responsible owner against the client's calendar and maintenance periods."
                },
                {
                    "key": "conflict_acknowledged",
                    "label": "Conflicts acknowledged",
                    "type": "checkbox",
                    "required": false,
                    "description": "Check only when conflicts exist and you are continuing over them. Leave unchecked when no conflicts exist."
                }
            ]),
        ),
        &["schedule_confirmed"],
    );
    let notice_task = human_task(
        "notice_task",
        "Review the client notice state",
        json!("Review the patch window notice state recorded for this window. If contacts were unavailable, the email transport is not configured, or any recipient failed, record the held or failed state honestly and arrange a manual follow-up. If the notice was skipped by choice, record that no notice was sent. Never record a sent state unless the message was actually queued. Record the recipients and the state in your completion note."),
        node_ref("open_window", "workDueAt"),
        json!([]),
    );
    let review_task = with_required_fields(
        human_task(
            "review_task",
            "Check maintenance periods and open risks",
            node_ref("risks_brief", "text"),
            node_ref("open_window", "workDueAt"),
            json!([
                {
                    "key": "risks_reviewed",
                    "label": "Maintenance periods and open risks reviewed",
                    "type": "checkbox",
                    "required": true,
                    "description": "Confirm you reviewed the maintenance periods, calendar exclusions and open high-priority tickets linked in the instructions."
                },
                {
                    "key": "record_links",
                    "label": "Record links reviewed",
                    "type": "text",
                    "required": false,
                    "description": "Links or record references for the conflicts, maintenance periods and tickets you reviewed."
                }
            ]),
        ),
        &["risks_reviewed"],
    );
    let line_up_task = human_task(
        "line_up_task",
        "Confirm the lined-up pre-window work",
        json!("Confirm the pre-window work for this patch window appears in the normal project task views and Today/My work, assigned to the responsible technician or team. Adjust assignees or due dates through the normal project task views if needed, then record the work reference in your completion note."),
        node_ref("open_window", "workDueAt"),
        json!([
            {
                "key": "work_reference",
                "label": "Work reference",
                "type": "text",
                "required": false,
                "description": "Optional project or task reference you confirmed."
            }
        ]),
    );
    let outcome_task = with_required_fields(
        human_task(
            "outcome_task",
            "Record the patch window outcome",
            json!("After the window, record what actually happened: went_ahead, blocked or cancelled. Choose the outcome, give notes and an evidence reference (change ticket, log or date), and check follow-up needed when incomplete work must be tracked. Nothing is pre-filled; a person must choose the outcome."),
            node_ref("open_window", "followupDueAt"),
            json!([
                {
                    "key": "outcome",
                    "label": "Window outcome",
                    "type": "select",
                    "required": true,
                    "options": ["went_ahead", "blocked", "cancelled"],
                    "description": "What actually happened to the patch window."
                },
                {
                    "key": "evidence",
                    "label": "Evidence reference",
                    "type": "text",
                    "required": true,
                    "description": "Change ticket, log name, report link or date that proves the outcome."
                },
                {
                    "key": "follow_up_needed",
                    "label": "Follow-up work needed",
                    "type": "checkbox",
                    "required": false,
                    "description": "Check when incomplete work needs a follow-up task even if the window went ahead."
                }
            ]),
        ),
        &["outcome", "evidence"],
    );
    json!([
        {
            "id": "open_window",
            "node_type": "patchWindow.open",
            "params": {}
        },
        {
            "id": "window_brief",
            "node_type": "value.template",
            "params": {
                "template": "Confirm the proposed patch window for {client}. Review the schedule against the client's calendar, appointments and maintenance periods.\n\n{risks}\n\nIf conflicts exist, check the conflict acknowledgement box only when you are explicitly continuing over them.",
                "fields": {
                    "client": node_ref("open_window", "clientName"),
                    "risks": node_ref("open_window", "riskSummary")
                }
            }
        },
        confirm_task,
        {
            "id": "confirm_action",
            "node_type": "patchWindow.confirm",
            "params": {
                "windowId": node_ref("open_window", "windowId"),
                "conflictAcknowledged": node_ref("confirm_window", "fields.conflict_acknowledged"),
                "notes": node_ref("confirm_window", "note")
            }
        },
        {
            "id": "notice_enabled",
            "node_type": "field.equals",
            "params": { "field": "inputs.send_notice", "value": true }
        },
        {
            "id": "notice_branch",
            "node_type": "flow.branch",
            "params": {
                "condition": "notice_enabled",
                "trueLabel": "send",
                "falseLabel": "skip"
            }
        },
        {
            "id": "send_notice",
            "node_type": "patchWindow.notify",
            "params": { "windowId": node_ref("open_window", "windowId") }
        },
        notice_task,
        {
            "id": "risks_brief",
            "node_type": "value.template",
            "params": {
                "template": "Review the maintenance periods, blackout notes, calendar exclusions and open high-priority tickets for this patch window:\n\n{risks}\n\nOpen each record, confirm whether it affects the window, and record the links and your decision.",
                "fields": {
                    "risks": node_ref("open_window", "riskSummary")
                }
            }
        },
        review_task,
        {
            "id": "record_risks",
            "node_type": "patchWindow.reviewRisks",
            "params": {
                "windowId": node_ref("open_window", "windowId"),
                "notes": node_ref("review_task", "note"),
                "links": node_ref("review_task", "fields.record_links")
            }
        },
        {
            "id": "line_up",
            "node_type": "patchWindow.lineUpWork",
            "params": { "windowId": node_ref("open_window", "windowId") }
        },
        line_up_task,
        outcome_task,
        {
            "id": "record_outcome",
            "node_type": "patchWindow.recordOutcome",
            "params": {
                "windowId": node_ref("open_window", "windowId"),
                "outcome": node_ref("outcome_task", "fields.outcome"),
                "notes": node_ref("outcome_task", "note"),
                "evidence": node_ref("outcome_task", "fields.evidence"),
                "followUpNeeded": node_ref("outcome_task", "fields.follow_up_needed")
            }
        },
        { "id": "stop", "node_type": "flow.stop", "params": {} }
    ])
}

fn edges() -> Value {
    json!([
        { "from": "open_window", "to": "window_brief" },
        { "from": "window_brief", "to": "confirm_window" },
        { "from": "confirm_window", "to": "confirm_action" },
        { "from": "confirm_action", "to": "notice_enabled" },
        { "from": "notice_enabled", "to": "notice_branch" },
        { "from": "notice_branch", "to": "send_notice", "label": "send" },
        { "from": "notice_branch", "to": "notice_task", "label": "skip" },
        { "from": "send_notice", "to": "notice_task" },
        { "from": "notice_task", "to": "risks_brief" },
        { "from": "risks_brief", "to": "review_task" },
        { "from": "review_task", "to": "record_risks" },
        { "from": "record_risks", "to": "line_up" },
        { "from": "line_up", "to": "line_up_task" },
        { "from": "line_up_task", "to": "outcome_task" },
        { "from": "outcome_task", "to": "record_outcome" },
        { "from": "record_outcome", "to": "stop" }
    ])
}

pub fn template() -> WorkflowTemplate {
    let inputs = inputs();
    let input_list = inputs.as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: PATCH_WINDOW_TEMPLATE_KEY.into(),
        version: 1,
        name: "Patch-window prep".into(),
        description: "Prepare a client patch window on a per-client schedule or an ad-hoc manual start: confirm the window and acknowledge conflicts, notify client contacts through the editable email template, review maintenance periods and open risks, line up pre-window project tasks for the responsible technician or team, and record the went ahead, blocked or cancelled outcome with follow-ups.".into(),
        category: "operations".into(),
        tags: vec![
            "default".into(),
            "patch".into(),
            "maintenance".into(),
            "schedule".into(),
            "change".into(),
        ],
        subject_kind: AutomationSubjectKind::Client,
        trigger_kind: "schedule".into(),
        trigger_event: Some("trigger.schedule".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs: input_list,
        steps: vec![
            "Open the patch window record with the configured lead time, timezone and a conflict and open-risk snapshot from existing appointments, calendar exclusions, maintenance periods and tickets".into(),
            "Confirm the schedule and window, requiring an explicit acknowledgement when continuing over a conflict".into(),
            "Notify the selected client contacts through the editable email template and normal outbound stack, recording each recipient's queued, held or failed state without duplicate sends".into(),
            "Review maintenance periods and open high-priority risks with links to the real records and record notes".into(),
            "Line up the responsible technician or team's pre-window project tasks with due dates before the window and a recorded reference".into(),
            "Record the went ahead, blocked or cancelled outcome with notes, evidence and follow-up work when the input asks".into(),
        ],
        version_notes: "Initial deterministic patch-window preparation template with per-client schedule, lead time, conflict acknowledgement, honest notice delivery state, linked risk review, lined-up work and recorded outcome.".into(),
        install_by_default: true,
        external_side_effects: true,
        document: json!({
            "version": "1",
            "loop_max_depth": 6,
            "execution_mode": "deterministic",
            "subject_kinds": ["client"],
            "duplicate_policy": "refuse_active",
            "inputs": inputs,
            "nodes": nodes(),
            "edges": edges()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_registry;
    use crate::patch_window::OUTCOMES;
    use crate::workflow_document::WorkflowDocument;
    use crate::workflow_subjects::validate_inputs;
    use crate::workflow_tasks::{EvidenceRules, HumanTaskSpec};
    use serde_json::Value;

    fn doc() -> WorkflowDocument {
        WorkflowDocument::parse(&template().document).expect("document validates")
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
    fn metadata_matches_the_patch_window_contract() {
        let tpl = template();
        tpl.validate().expect("template validates");
        assert_eq!(tpl.key, PATCH_WINDOW_TEMPLATE_KEY);
        assert_eq!(tpl.key, "patch-window-prep");
        assert_eq!(tpl.version, 1);
        assert_eq!(tpl.subject_kind, AutomationSubjectKind::Client);
        assert_eq!(tpl.trigger_kind, "schedule");
        assert_eq!(tpl.trigger_event.as_deref(), Some("trigger.schedule"));
        assert_eq!(tpl.execution_mode, "deterministic");
        assert!(tpl.ai_requirements.is_empty());
        assert!(tpl.deterministic_fallback.is_none());
        assert!(tpl.install_by_default);
        assert!(tpl.external_side_effects);
        assert!(!tpl.description.trim().is_empty());
        assert!(!tpl.category.trim().is_empty());
        assert!(!tpl.tags.is_empty());
        assert!(!tpl.steps.is_empty());
        assert!(!tpl.version_notes.trim().is_empty());
        assert_eq!(
            tpl.inputs.len(),
            tpl.document["inputs"]
                .as_array()
                .expect("document inputs")
                .len()
        );
    }

    #[test]
    fn all_inputs_are_optional_with_defaults_so_an_empty_schedule_validates() {
        let tpl = template();
        let parsed = doc();
        assert_eq!(
            serde_json::to_value(&parsed.inputs).unwrap(),
            Value::Array(tpl.inputs.clone())
        );
        let defaults = validate_inputs(&parsed.inputs, Some(&json!({})))
            .expect("empty schedule inputs validate");
        assert_eq!(defaults["lead_time_hours"], json!(72));
        assert_eq!(defaults["duration_hours"], json!(2));
        assert_eq!(defaults["scope"], json!("Client-wide patch window"));
        assert_eq!(defaults["responsible_team"], json!("operations"));
        assert_eq!(defaults["send_notice"], json!(true));
        assert_eq!(defaults["followup_on_incomplete"], json!(true));
        assert!(!defaults.contains_key("responsible_user_id"));

        let configured = validate_inputs(
            &parsed.inputs,
            Some(&json!({
                "lead_time_hours": 48,
                "timezone": "America/New_York",
                "responsible_team": "Network operations",
                "responsible_user_id": "00000000-0000-4000-8000-000000000031",
                "notify_emails": "it@client.example",
                "followup_on_incomplete": false
            })),
        )
        .expect("configured schedule inputs validate");
        assert_eq!(configured["lead_time_hours"], json!(48));
        assert_eq!(configured["notify_emails"], json!("it@client.example"));
        assert!(
            validate_inputs(&parsed.inputs, Some(&json!({ "unknown": true }))).is_err(),
            "unknown keys are refused"
        );
        assert!(
            validate_inputs(&parsed.inputs, Some(&json!({ "responsible_user_id": "not-a-uuid" })))
                .is_err()
        );
    }

    #[test]
    fn every_node_is_executable_and_the_graph_is_a_single_entry_dag() {
        let parsed = doc();
        assert!(!parsed.uses_ai(), "deterministic workflow uses no AI nodes");
        assert_eq!(parsed.effective_execution_mode().as_str(), "deterministic");
        assert_eq!(parsed.nodes[0].id, "open_window");
        assert_eq!(parsed.nodes[0].node_type, "patchWindow.open");
        assert!(parsed.incoming("open_window").is_empty());
        assert!(parsed.incoming("stop").is_empty() == false);
        assert!(parsed.outgoing("stop").is_empty());
        for node in &parsed.nodes {
            let declared = node_registry::get(&node.node_type).expect("node kind exists");
            assert!(declared.executable, "{} must be executable", node.node_type);
            assert_ne!(declared.family, node_registry::NodeFamily::Trigger);
        }
        for expected in [
            "patchWindow.open",
            "patchWindow.confirm",
            "patchWindow.notify",
            "patchWindow.reviewRisks",
            "patchWindow.lineUpWork",
            "patchWindow.recordOutcome",
            "human.task",
            "value.template",
            "flow.branch",
            "flow.stop",
        ] {
            assert!(
                parsed.nodes.iter().any(|n| n.node_type == expected),
                "missing node type {expected}"
            );
        }
    }

    #[test]
    fn the_five_required_steps_are_evidence_gated_human_tasks() {
        let tpl = template();
        let parsed = doc();
        let tasks: Vec<_> = parsed
            .nodes
            .iter()
            .filter(|n| n.node_type == "human.task")
            .collect();
        assert_eq!(tasks.len(), 5, "five required prep steps");
        assert_eq!(
            tasks.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec![
                "confirm_window",
                "notice_task",
                "review_task",
                "line_up_task",
                "outcome_task"
            ]
        );
        for node in &tasks {
            let params = node_param(&tpl.document, &node.id);
            let resolved_fields = params.get("fields").cloned().unwrap_or(json!([]));
            let resolved_evidence = params.get("evidence").cloned().unwrap_or(json!({}));
            let spec = HumanTaskSpec::from_params(&json!({
                "title": params["title"],
                "assignee": params["assignee"],
                "expiresIn": params["expiresIn"],
                "onExpiry": params["onExpiry"],
                "fields": resolved_fields,
                "evidence": resolved_evidence,
            }))
            .unwrap_or_else(|e| panic!("{} task spec: {e}", node.id));
            assert_eq!(spec.assignee.kind.as_str(), "starter");
            assert!(spec.due_at.is_none() && spec.due_in_secs.is_none());
            assert!(spec.expires_in_secs > 0);
            assert!(spec.evidence.require_note, "{} requires a note", node.id);
            assert!(params.get("default").is_none());
        }
        let outcome = node_param(&tpl.document, "outcome_task");
        let outcome_select = outcome["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == "outcome")
            .expect("outcome field");
        assert_eq!(
            outcome_select["options"],
            json!(OUTCOMES.iter().collect::<Vec<_>>())
        );
        for (node_id, required) in [
            ("confirm_window", "schedule_confirmed"),
            ("review_task", "risks_reviewed"),
            ("outcome_task", "outcome"),
            ("outcome_task", "evidence"),
        ] {
            let params = node_param(&tpl.document, node_id);
            let evidence: EvidenceRules =
                serde_json::from_value(params["evidence"].clone()).expect("evidence rules");
            assert!(
                evidence.required_fields.contains(&required.to_string()),
                "{node_id} requires {required}"
            );
        }
    }

    #[test]
    fn document_uses_lead_time_refs_and_never_claims_a_sent_email() {
        let tpl = template();
        let open = node_param(&tpl.document, "open_window");
        assert!(open.as_object().unwrap().is_empty());

        let confirm = node_param(&tpl.document, "confirm_action");
        assert_eq!(confirm["windowId"], node_ref("open_window", "windowId"));
        assert_eq!(
            confirm["conflictAcknowledged"],
            node_ref("confirm_window", "fields.conflict_acknowledged")
        );

        let notify = node_param(&tpl.document, "send_notice");
        assert_eq!(notify["windowId"], node_ref("open_window", "windowId"));
        let risks = node_param(&tpl.document, "record_risks");
        assert_eq!(
            risks["links"],
            node_ref("review_task", "fields.record_links")
        );
        let outcome = node_param(&tpl.document, "record_outcome");
        assert_eq!(outcome["outcome"], node_ref("outcome_task", "fields.outcome"));
        assert_eq!(
            outcome["evidence"],
            node_ref("outcome_task", "fields.evidence")
        );
        assert_eq!(
            outcome["followUpNeeded"],
            node_ref("outcome_task", "fields.follow_up_needed")
        );

        let text = tpl.document.to_string();
        assert!(!text.contains("\"sent\":true"));
        assert!(!text.contains("\"deliveryState\":\"sent\""));
        let branch = node_param(&tpl.document, "notice_branch");
        assert_eq!(branch["condition"], json!("notice_enabled"));
        assert_eq!(branch["trueLabel"], json!("send"));
        assert_eq!(branch["falseLabel"], json!("skip"));
    }
}
