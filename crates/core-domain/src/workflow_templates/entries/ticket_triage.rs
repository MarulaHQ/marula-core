use crate::automations::AutomationSubjectKind;
use crate::workflow_templates::WorkflowTemplate;
use serde_json::Value;

const DOCUMENT_JSON: &str = r###"{
    "version": "1",
    "loop_max_depth": 2,
    "execution_mode": "deterministic",
    "subject_kinds": [
        "ticket"
    ],
    "duplicate_policy": "refuse_active",
    "inputs": [
        {
            "key": "type_id",
            "label": "Ticket type",
            "type": "text",
            "required": false,
            "description": "Optional ticket type UUID. It must name an active type in this organisation; unknown or retired ids refuse the step."
        },
        {
            "key": "category_id",
            "label": "Ticket category",
            "type": "text",
            "required": false,
            "description": "Optional ticket category UUID. It must name an active category in this organisation; unknown or retired ids refuse the step."
        },
        {
            "key": "tag",
            "label": "Tag",
            "type": "text",
            "required": false,
            "description": "Optional tag name to apply. Setting a tag replaces the ticket's existing tags; leave blank to leave tags unchanged."
        },
        {
            "key": "priority",
            "label": "Priority",
            "type": "select",
            "required": false,
            "description": "Optional priority tier. Leave blank to keep the ticket's current priority.",
            "options": [
                "p1",
                "p2",
                "p3",
                "p4"
            ]
        },
        {
            "key": "sla_policy_id",
            "label": "SLA policy",
            "type": "text",
            "required": false,
            "description": "Optional SLA policy UUID. Leave blank to keep the ticket's current SLA; when priority is supplied without a policy, the organisation default policy recalculates the clocks."
        },
        {
            "key": "board_id",
            "label": "Target board",
            "type": "text",
            "required": false,
            "description": "Optional board UUID to move the ticket to. Leave blank to keep the ticket on its current board."
        },
        {
            "key": "status",
            "label": "Status",
            "type": "text",
            "required": false,
            "description": "Optional status name. With a board it selects the status on the target board; alone it transitions the ticket on its current board."
        },
        {
            "key": "assignee_id",
            "label": "Assignee",
            "type": "user",
            "required": false,
            "description": "Optional staff user to assign. Must be an active member of this organisation."
        },
        {
            "key": "needs_follow_up",
            "label": "Create a follow-up task",
            "type": "boolean",
            "required": false,
            "description": "When true, add a follow-up task for missing information after the first response is recorded.",
            "default": false
        }
    ],
    "nodes": [
        {
            "id": "check_type",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.type_id"
            }
        },
        {
            "id": "branch_type",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_type"
            }
        },
        {
            "id": "set_type",
            "node_type": "ticket.update",
            "params": {
                "fields": {
                    "typeId": {
                        "$ref": {
                            "from": "inputs",
                            "path": "type_id"
                        }
                    }
                }
            }
        },
        {
            "id": "check_category",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.category_id"
            }
        },
        {
            "id": "branch_category",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_category"
            }
        },
        {
            "id": "set_category",
            "node_type": "ticket.update",
            "params": {
                "fields": {
                    "categoryId": {
                        "$ref": {
                            "from": "inputs",
                            "path": "category_id"
                        }
                    }
                }
            }
        },
        {
            "id": "check_tag",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.tag"
            }
        },
        {
            "id": "branch_tag",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_tag"
            }
        },
        {
            "id": "set_tag",
            "node_type": "ticket.setTags",
            "params": {
                "tags": [
                    {
                        "$ref": {
                            "from": "inputs",
                            "path": "tag"
                        }
                    }
                ]
            }
        },
        {
            "id": "check_priority",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.priority"
            }
        },
        {
            "id": "branch_priority",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_priority"
            }
        },
        {
            "id": "set_priority",
            "node_type": "ticket.setPriority",
            "params": {
                "priority": {
                    "$ref": {
                        "from": "inputs",
                        "path": "priority"
                    }
                }
            }
        },
        {
            "id": "check_sla",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.sla_policy_id"
            }
        },
        {
            "id": "branch_sla",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_sla"
            }
        },
        {
            "id": "apply_policy_sla",
            "node_type": "ticket.applySla",
            "params": {
                "policyId": {
                    "$ref": {
                        "from": "inputs",
                        "path": "sla_policy_id"
                    }
                }
            }
        },
        {
            "id": "check_priority_for_sla",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.priority"
            }
        },
        {
            "id": "branch_priority_for_sla",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_priority_for_sla"
            }
        },
        {
            "id": "apply_default_sla",
            "node_type": "ticket.applySla",
            "params": {}
        },
        {
            "id": "check_board",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.board_id"
            }
        },
        {
            "id": "branch_board",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_board"
            }
        },
        {
            "id": "check_status_only",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.status"
            }
        },
        {
            "id": "branch_status_only",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_status_only"
            }
        },
        {
            "id": "transition_status",
            "node_type": "ticket.transition",
            "params": {
                "status": {
                    "$ref": {
                        "from": "inputs",
                        "path": "status"
                    }
                }
            }
        },
        {
            "id": "check_move_status",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.status"
            }
        },
        {
            "id": "branch_move_status",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_move_status"
            }
        },
        {
            "id": "move_board",
            "node_type": "ticket.moveToBoard",
            "params": {
                "boardId": {
                    "$ref": {
                        "from": "inputs",
                        "path": "board_id"
                    }
                }
            }
        },
        {
            "id": "move_board_status",
            "node_type": "ticket.moveToBoard",
            "params": {
                "boardId": {
                    "$ref": {
                        "from": "inputs",
                        "path": "board_id"
                    }
                },
                "status": {
                    "$ref": {
                        "from": "inputs",
                        "path": "status"
                    }
                }
            }
        },
        {
            "id": "check_assignee",
            "node_type": "field.isEmpty",
            "params": {
                "field": "inputs.assignee_id"
            }
        },
        {
            "id": "branch_assignee",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_assignee"
            }
        },
        {
            "id": "assign_ticket",
            "node_type": "ticket.assign",
            "params": {
                "userId": {
                    "$ref": {
                        "from": "inputs",
                        "path": "assignee_id"
                    }
                }
            }
        },
        {
            "id": "record_response",
            "node_type": "human.task",
            "params": {
                "title": "Record the first response",
                "instructions": "Reply to the client through the ticket's own comment or email path, then complete this task with the reply details. Completing the task does not create a reply or a first-response timestamp; the next step checks that a real staff-authored response exists on the ticket and links it.",
                "assignee": {
                    "kind": "any"
                },
                "dueIn": "8h",
                "expiresIn": "72h",
                "onExpiry": "fail",
                "checklist": [
                    "Reply to the client from the ticket's existing comment or email path.",
                    "Confirm the response is authored by a staff member, not by the workflow.",
                    "Complete this task with the reply details so the workflow can verify and link the real response."
                ],
                "fields": [
                    {
                        "key": "first_response_channel",
                        "label": "How did you reply?",
                        "type": "select",
                        "required": true,
                        "options": [
                            "ticket_comment",
                            "email"
                        ]
                    },
                    {
                        "key": "first_response_summary",
                        "label": "What did you send?",
                        "type": "long_text",
                        "required": true
                    }
                ],
                "evidence": {
                    "requireNote": true,
                    "minAttachments": 0
                }
            }
        },
        {
            "id": "check_response_completed",
            "node_type": "field.equals",
            "params": {
                "field": "nodes.record_response.outcome",
                "value": "completed"
            }
        },
        {
            "id": "branch_response_completed",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_response_completed"
            }
        },
        {
            "id": "verify_response",
            "node_type": "ticket.verifyFirstResponse",
            "params": {}
        },
        {
            "id": "check_follow_up",
            "node_type": "field.equals",
            "params": {
                "field": "inputs.needs_follow_up",
                "value": true
            }
        },
        {
            "id": "branch_follow_up",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_follow_up"
            }
        },
        {
            "id": "follow_up_task",
            "node_type": "human.task",
            "params": {
                "title": "Follow up on missing information",
                "instructions": "List what is missing from the request and ask the client for it through the ticket's existing note or email path. If the board has a waiting status, enter its exact name below; the workflow transitions the ticket after you complete the task.",
                "assignee": {
                    "kind": "any"
                },
                "dueIn": "24h",
                "expiresIn": "72h",
                "onExpiry": "continue",
                "checklist": [
                    "List what is missing from the request.",
                    "Ask the client for the missing information through the ticket's existing path.",
                    "Enter a waiting status name only when the board has one and the ticket should wait on the client."
                ],
                "fields": [
                    {
                        "key": "waiting_status",
                        "label": "Waiting status name",
                        "type": "text",
                        "required": false,
                        "description": "Exact status name on the ticket's board. Leave blank to leave the status unchanged."
                    },
                    {
                        "key": "missing_information",
                        "label": "What is missing?",
                        "type": "long_text",
                        "required": true
                    }
                ],
                "evidence": {
                    "requireNote": true,
                    "minAttachments": 0
                }
            }
        },
        {
            "id": "check_follow_completed",
            "node_type": "field.equals",
            "params": {
                "field": "nodes.follow_up_task.outcome",
                "value": "completed"
            }
        },
        {
            "id": "branch_follow_completed",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_follow_completed"
            }
        },
        {
            "id": "check_waiting_status",
            "node_type": "field.isEmpty",
            "params": {
                "field": "nodes.follow_up_task.fields.waiting_status"
            }
        },
        {
            "id": "branch_waiting_status",
            "node_type": "flow.branch",
            "params": {
                "condition": "check_waiting_status"
            }
        },
        {
            "id": "transition_waiting",
            "node_type": "ticket.transition",
            "params": {
                "status": {
                    "$ref": {
                        "node": "follow_up_task",
                        "path": "fields.waiting_status"
                    }
                }
            }
        },
        {
            "id": "stop",
            "node_type": "flow.stop",
            "params": {}
        }
    ],
    "edges": [
        {
            "from": "check_type",
            "to": "branch_type"
        },
        {
            "from": "branch_type",
            "to": "check_category",
            "label": "true"
        },
        {
            "from": "branch_type",
            "to": "set_type",
            "label": "false"
        },
        {
            "from": "set_type",
            "to": "check_category"
        },
        {
            "from": "check_category",
            "to": "branch_category"
        },
        {
            "from": "branch_category",
            "to": "check_tag",
            "label": "true"
        },
        {
            "from": "branch_category",
            "to": "set_category",
            "label": "false"
        },
        {
            "from": "set_category",
            "to": "check_tag"
        },
        {
            "from": "check_tag",
            "to": "branch_tag"
        },
        {
            "from": "branch_tag",
            "to": "check_priority",
            "label": "true"
        },
        {
            "from": "branch_tag",
            "to": "set_tag",
            "label": "false"
        },
        {
            "from": "set_tag",
            "to": "check_priority"
        },
        {
            "from": "check_priority",
            "to": "branch_priority"
        },
        {
            "from": "branch_priority",
            "to": "check_sla",
            "label": "true"
        },
        {
            "from": "branch_priority",
            "to": "set_priority",
            "label": "false"
        },
        {
            "from": "set_priority",
            "to": "check_sla"
        },
        {
            "from": "check_sla",
            "to": "branch_sla"
        },
        {
            "from": "branch_sla",
            "to": "apply_policy_sla",
            "label": "false"
        },
        {
            "from": "branch_sla",
            "to": "check_priority_for_sla",
            "label": "true"
        },
        {
            "from": "apply_policy_sla",
            "to": "check_board"
        },
        {
            "from": "check_priority_for_sla",
            "to": "branch_priority_for_sla"
        },
        {
            "from": "branch_priority_for_sla",
            "to": "check_board",
            "label": "true"
        },
        {
            "from": "branch_priority_for_sla",
            "to": "apply_default_sla",
            "label": "false"
        },
        {
            "from": "apply_default_sla",
            "to": "check_board"
        },
        {
            "from": "check_board",
            "to": "branch_board"
        },
        {
            "from": "branch_board",
            "to": "check_status_only",
            "label": "true"
        },
        {
            "from": "branch_board",
            "to": "check_move_status",
            "label": "false"
        },
        {
            "from": "check_status_only",
            "to": "branch_status_only"
        },
        {
            "from": "branch_status_only",
            "to": "check_assignee",
            "label": "true"
        },
        {
            "from": "branch_status_only",
            "to": "transition_status",
            "label": "false"
        },
        {
            "from": "transition_status",
            "to": "check_assignee"
        },
        {
            "from": "check_move_status",
            "to": "branch_move_status"
        },
        {
            "from": "branch_move_status",
            "to": "move_board",
            "label": "true"
        },
        {
            "from": "branch_move_status",
            "to": "move_board_status",
            "label": "false"
        },
        {
            "from": "move_board",
            "to": "check_assignee"
        },
        {
            "from": "move_board_status",
            "to": "check_assignee"
        },
        {
            "from": "check_assignee",
            "to": "branch_assignee"
        },
        {
            "from": "branch_assignee",
            "to": "record_response",
            "label": "true"
        },
        {
            "from": "branch_assignee",
            "to": "assign_ticket",
            "label": "false"
        },
        {
            "from": "assign_ticket",
            "to": "record_response"
        },
        {
            "from": "record_response",
            "to": "check_response_completed"
        },
        {
            "from": "check_response_completed",
            "to": "branch_response_completed"
        },
        {
            "from": "branch_response_completed",
            "to": "verify_response",
            "label": "true"
        },
        {
            "from": "branch_response_completed",
            "to": "check_follow_up",
            "label": "false"
        },
        {
            "from": "verify_response",
            "to": "check_follow_up"
        },
        {
            "from": "check_follow_up",
            "to": "branch_follow_up"
        },
        {
            "from": "branch_follow_up",
            "to": "follow_up_task",
            "label": "true"
        },
        {
            "from": "branch_follow_up",
            "to": "stop",
            "label": "false"
        },
        {
            "from": "follow_up_task",
            "to": "check_follow_completed"
        },
        {
            "from": "check_follow_completed",
            "to": "branch_follow_completed"
        },
        {
            "from": "branch_follow_completed",
            "to": "check_waiting_status",
            "label": "true"
        },
        {
            "from": "branch_follow_completed",
            "to": "stop",
            "label": "false"
        },
        {
            "from": "check_waiting_status",
            "to": "branch_waiting_status"
        },
        {
            "from": "branch_waiting_status",
            "to": "stop",
            "label": "true"
        },
        {
            "from": "branch_waiting_status",
            "to": "transition_waiting",
            "label": "false"
        },
        {
            "from": "transition_waiting",
            "to": "stop"
        }
    ]
}"###;

pub fn template() -> WorkflowTemplate {
    // The static literal is validated by the template tests; a parse failure
    // returns null rather than panicking on a production path.
    let document: Value = serde_json::from_str(DOCUMENT_JSON).unwrap_or(Value::Null);
    let inputs = document["inputs"].as_array().cloned().unwrap_or_default();
    WorkflowTemplate {
        key: "ticket-triage".into(),
        version: 1,
        name: "Ticket triage & routing".into(),
        description: "Classifies, prioritises, SLA-binds and routes a ticket from the inputs supplied, then asks a person to record the first response and verifies that a real staff response exists before the run can finish.".into(),
        category: "tickets".into(),
        tags: vec![
            "default".into(),
            "ticket".into(),
            "triage".into(),
            "routing".into(),
        ],
        subject_kind: AutomationSubjectKind::Ticket,
        trigger_kind: "event".into(),
        trigger_event: Some("ticket.created".into()),
        execution_mode: "deterministic".into(),
        ai_requirements: vec![],
        deterministic_fallback: None,
        required_setup: vec![],
        inputs,
        steps: vec![
            "Classify the ticket: apply the submitted ticket type, category and tag through validated ticket writes when provided.".into(),
            "Set priority and SLA: set the submitted priority; apply the chosen SLA policy, or recalculate under the organisation default when priority changes, and leave the existing SLA alone when neither is chosen.".into(),
            "Route the ticket: move it to the chosen board and status, or transition status on its current board, and assign the chosen staff user.".into(),
            "Record the first response: a checklist task asks a person to reply to the client, and the workflow verifies a real staff-authored response exists before linking it.".into(),
            "Optional follow-up: when requested, create a task for missing information and transition the ticket to the waiting status the person records.".into(),
        ],
        version_notes: "Initial deterministic ticket triage and routing workflow with validated field writes, SLA recalculation, routing, first-response verification and optional follow-up.".into(),
        install_by_default: true,
        external_side_effects: true,
        document,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::{DuplicatePolicy, WorkflowDocument};
    use serde_json::json;
    use std::collections::BTreeSet;

    fn doc() -> (WorkflowTemplate, WorkflowDocument) {
        let template = template();
        let doc = WorkflowDocument::parse(&template.document).expect("document validates");
        (template, doc)
    }

    fn incoming_branch_field<'a>(doc: &'a WorkflowDocument, node_id: &str) -> Vec<&'a str> {
        doc.incoming(node_id)
            .into_iter()
            .filter_map(|edge| {
                let branch = doc.node(&edge.from)?;
                if branch.node_type != "flow.branch" {
                    return None;
                }
                let condition = branch.params.get("condition")?.as_str()?;
                doc.node(condition)?
                    .params
                    .get("field")
                    .and_then(Value::as_str)
            })
            .collect()
    }

    #[test]
    fn ticket_triage_template_metadata_and_flags_are_complete() {
        let template = template();
        template.validate().expect("template validates");
        assert_eq!(template.key, "ticket-triage");
        assert_eq!(template.version, 1);
        assert_eq!(template.subject_kind, AutomationSubjectKind::Ticket);
        assert_eq!(template.trigger_kind, "event");
        assert_eq!(template.trigger_event.as_deref(), Some("ticket.created"));
        assert_eq!(template.execution_mode, "deterministic");
        assert!(template.ai_requirements.is_empty());
        assert!(template.deterministic_fallback.is_none());
        assert!(template.required_setup.is_empty());
        assert!(template.install_by_default);
        assert!(template.external_side_effects);
        assert!(!template.name.trim().is_empty());
        assert!(!template.description.trim().is_empty());
        assert!(!template.category.trim().is_empty());
        assert!(!template.tags.is_empty());
        assert!(!template.steps.is_empty());
        assert!(!template.version_notes.trim().is_empty());
        assert_eq!(
            template.inputs.len(),
            template.document["inputs"]
                .as_array()
                .expect("document inputs")
                .len()
        );
    }

    #[test]
    fn ticket_triage_document_is_deterministic_and_refuses_duplicate_active_runs() {
        let (template, doc) = doc();
        assert_eq!(doc.duplicate_policy, DuplicatePolicy::RefuseActive);
        assert!(doc.refuses_duplicate_active());
        assert_eq!(
            doc.effective_execution_mode(),
            crate::workflow_document::WorkflowExecutionMode::Deterministic
        );
        assert!(
            !doc.uses_ai(),
            "the default triage workflow uses no AI node"
        );
        assert_eq!(
            doc.subject_kinds,
            vec![AutomationSubjectKind::Ticket],
            "the template is scoped to tickets"
        );
        assert_eq!(
            template.subject_kinds(),
            vec![AutomationSubjectKind::Ticket],
            "declared and document subject kinds agree"
        );
    }

    #[test]
    fn ticket_triage_inputs_are_honest_and_nothing_guesses_a_classification() {
        let (_template, doc) = doc();
        for input in &doc.inputs {
            assert!(!input.required, "{} is optional", input.key);
            match input.key.as_str() {
                "priority" | "type_id" | "category_id" | "sla_policy_id" | "board_id"
                | "status" | "assignee_id" | "tag" => {
                    assert!(
                        input.default.is_none(),
                        "{} must have no guessed default",
                        input.key
                    );
                }
                "needs_follow_up" => {
                    assert_eq!(input.default.as_ref(), Some(&json!(false)));
                }
                other => panic!("unexpected input {other:?}"),
            }
        }
        let keys: BTreeSet<&str> = doc.inputs.iter().map(|i| i.key.as_str()).collect();
        for expected in [
            "type_id",
            "category_id",
            "tag",
            "priority",
            "sla_policy_id",
            "board_id",
            "status",
            "assignee_id",
            "needs_follow_up",
        ] {
            assert!(keys.contains(expected), "missing input {expected}");
        }
    }

    #[test]
    fn ticket_triage_covers_the_required_actions_and_human_tasks() {
        let (_template, doc) = doc();
        let types: Vec<&str> = doc.nodes.iter().map(|n| n.node_type.as_str()).collect();
        for required in [
            "ticket.update",
            "ticket.setTags",
            "ticket.setPriority",
            "ticket.applySla",
            "ticket.moveToBoard",
            "ticket.transition",
            "ticket.assign",
            "human.task",
            "ticket.verifyFirstResponse",
        ] {
            assert!(types.contains(&required), "document must use {required}");
        }
        let human_tasks: Vec<_> = doc
            .nodes
            .iter()
            .filter(|n| n.node_type == "human.task")
            .collect();
        assert!(human_tasks.len() >= 2, "response and follow-up tasks exist");
        let response = doc.node("record_response").expect("response task");
        let checklist = response
            .params
            .get("checklist")
            .and_then(Value::as_array)
            .expect("checklist");
        assert!(!checklist.is_empty());
        assert!(
            response.params["title"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("first response"),
            "the response task names the first response"
        );
    }

    #[test]
    fn conditional_actions_are_gated_by_the_input_or_field_they_reference() {
        let (_template, doc) = doc();
        let expectations = [
            ("set_type", "inputs.type_id"),
            ("set_category", "inputs.category_id"),
            ("set_tag", "inputs.tag"),
            ("set_priority", "inputs.priority"),
            ("apply_policy_sla", "inputs.sla_policy_id"),
            ("apply_default_sla", "inputs.priority"),
            ("transition_status", "inputs.status"),
            ("move_board", "inputs.status"),
            ("move_board_status", "inputs.status"),
            ("assign_ticket", "inputs.assignee_id"),
            (
                "transition_waiting",
                "nodes.follow_up_task.fields.waiting_status",
            ),
        ];
        for (node_id, field) in expectations {
            assert!(doc.node(node_id).is_some(), "{node_id} exists");
            let gates = incoming_branch_field(&doc, node_id);
            assert!(
                gates.contains(&field),
                "{node_id} must be gated by its branch condition on {field}, got {gates:?}"
            );
        }
    }

    #[test]
    fn first_response_verification_runs_only_after_the_completed_response_task() {
        let (_template, doc) = doc();
        let verify = doc.node("verify_response").expect("verify node");
        assert_eq!(verify.node_type, "ticket.verifyFirstResponse");
        let checks = incoming_branch_field(&doc, "verify_response");
        assert_eq!(checks, vec!["nodes.record_response.outcome"]);
        let branch = doc
            .incoming("verify_response")
            .into_iter()
            .find_map(|edge| doc.node(&edge.from))
            .expect("branch edge");
        assert_eq!(branch.node_type, "flow.branch");
        let condition_id = branch.params["condition"].as_str().expect("condition");
        let condition = doc.node(condition_id).expect("condition node");
        assert_eq!(
            condition.params["value"],
            json!("completed"),
            "verification is only entered when the response task was completed, not waived"
        );
        // The verify node is reachable only from the response task's branch.
        let response_branch = doc
            .node("branch_response_completed")
            .expect("response branch");
        assert_eq!(response_branch.params["condition"], json!(condition_id));
        assert!(doc
            .outgoing("record_response")
            .iter()
            .any(|edge| edge.to == "check_response_completed"));
    }
}
