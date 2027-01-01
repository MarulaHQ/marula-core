//! Side-effect-free workflow simulation (issue #525).
//!
//! Pure preview of a validated document against a subject/event/inputs:
//! walks the graph, evaluates value and condition nodes, follows branches,
//! expands bounded foreach previews, and reports what would run/change
//! without touching any record, creating a task, calling a model or
//! sending a notification. Every action node becomes a planned effect;
//! every AI node is marked preview/not-called; every `human.task` becomes a
//! preview task. The core-api route owns the one durable trace (audit +
//! `workflow.simulated` event).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::node_registry::{self, ExecutorPath, ParamRef};
use crate::workflow_document::{
    self, WorkflowCursor, WorkflowDocument, WorkflowNode, DEFAULT_FALSE_LABEL, DEFAULT_TRUE_LABEL,
    ERROR_LABEL, FLOW_ABANDON, FLOW_AWAIT_APPROVAL, FLOW_BRANCH, FLOW_DEADLINE, FLOW_DELAY,
    FLOW_FAIL, FLOW_FOREACH, FLOW_JOIN, FLOW_PARALLEL, FLOW_STOP, FLOW_SWITCH, FLOW_WAIT_FOR,
    FLOW_WAIT_FOR_ALL, FLOW_WAIT_UNTIL, HUMAN_TASK,
};
use crate::workflow_subjects::{WorkflowInputDef, WorkflowInputType};
use crate::workflow_tasks::{self, HumanTaskSpec};

/// One predicted step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimStep {
    pub node_id: String,
    pub node_type: String,
    /// `would_run`, `would_wait`, `would_pause_task`, `preview_ai`,
    /// `skipped`, `failed`, `terminal`, `preview`
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iteration: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

/// Whether the simulated walk should keep going or stop at a terminal or
/// uncatchable failure node. Propagated out of foreach bodies too, matching
/// the worker's stop semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimFlow {
    Continue,
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimOutcome {
    pub mode: String,
    pub uses_ai: bool,
    pub steps: Vec<SimStep>,
    /// Planned side effects (no action was performed).
    pub effects: Vec<Value>,
    /// Preview human tasks (no row/notification was created).
    pub human_tasks: Vec<Value>,
    /// AI steps (preview only unless explicitly invoked by a caller).
    pub ai_steps: Vec<Value>,
    /// Non-fatal simulation notes/errors.
    pub warnings: Vec<String>,
}

struct SimContext {
    event: Value,
    subject: Value,
    inputs: BTreeMap<String, Value>,
    now: DateTime<Utc>,
    include_ai: bool,
}

/// Runs a pure simulation. `subject_snapshot` is the resolved subject
/// record snapshot (or an empty object); `event` is the triggering payload
/// (synthetic for manual runs).
pub fn simulate(
    doc: &WorkflowDocument,
    event: &Value,
    subject: &Value,
    inputs: &BTreeMap<String, Value>,
    include_ai: bool,
    now: DateTime<Utc>,
) -> SimOutcome {
    let ctx = SimContext {
        event: event.clone(),
        subject: subject.clone(),
        inputs: inputs.clone(),
        now,
        include_ai,
    };
    let mut steps = Vec::new();
    let mut effects = Vec::new();
    let mut human_tasks = Vec::new();
    let mut ai_steps = Vec::new();
    let mut warnings = Vec::new();
    let mut cursor = WorkflowCursor::start();
    cursor.inputs = inputs.clone();
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > 2_000 {
            warnings.push("simulation step budget reached".into());
            break;
        }
        let Some(node) = cursor.next_ready(doc).cloned() else {
            break;
        };
        let flow = simulate_node(
            &ctx,
            doc,
            &mut cursor,
            &node,
            None,
            &mut steps,
            &mut effects,
            &mut human_tasks,
            &mut ai_steps,
            &mut warnings,
        );
        if flow == SimFlow::Terminal {
            break;
        }
    }
    SimOutcome {
        mode: doc.effective_execution_mode().as_str().to_string(),
        uses_ai: doc.uses_ai(),
        steps,
        effects,
        human_tasks,
        ai_steps,
        warnings,
    }
}

#[allow(clippy::too_many_arguments)]
fn simulate_node(
    ctx: &SimContext,
    doc: &WorkflowDocument,
    cursor: &mut WorkflowCursor,
    node: &WorkflowNode,
    iteration: Option<i32>,
    steps: &mut Vec<SimStep>,
    effects: &mut Vec<Value>,
    human_tasks: &mut Vec<Value>,
    ai_steps: &mut Vec<Value>,
    warnings: &mut Vec<String>,
) -> SimFlow {
    let resolved = resolve_sim_params(ctx, cursor, &node.params);
    let params = match &resolved {
        Ok(v) => v.clone(),
        Err(error) => {
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: "failed".into(),
                iteration,
                detail: Some(json!({ "error": error })),
            });
            return sim_failure_flow(
                doc,
                cursor,
                node,
                json!({ "error": error, "errorCode": "unresolved_reference" }),
            );
        }
    };
    let rnode = WorkflowNode {
        params: params.clone(),
        ..node.clone()
    };
    let executor = node_registry::get(&node.node_type).map(|d| d.executor);
    // Value / condition nodes produce outputs the simulation follows.
    if matches!(executor, Some(ExecutorPath::Value)) {
        let out = sim_value(&rnode, ctx, cursor);
        let failed = out.get("__error").is_some();
        let output = if failed {
            json!({ "error": out.get("__error") })
        } else {
            out
        };
        steps.push(SimStep {
            node_id: node.id.clone(),
            node_type: node.node_type.clone(),
            status: if failed {
                "failed".into()
            } else {
                "would_run".into()
            },
            iteration,
            detail: Some(output.clone()),
        });
        if let Some(error) = output.get("__error").cloned() {
            warnings.push(format!("{}: {}", node.id, error));
            return sim_failure_flow(
                doc,
                cursor,
                &rnode,
                json!({ "error": error, "errorCode": "value_node_failed" }),
            );
        }
        cursor.record_node(&node.id, output);
        cursor.fire_all_outgoing(doc, &node.id);
        return SimFlow::Continue;
    }
    if matches!(executor, Some(ExecutorPath::Condition)) {
        let matched = sim_condition(&rnode, ctx, cursor);
        let output = if node.node_type == "decision.matches" {
            json!({ "matched": false, "preview": true, "reason": "recorded_answer_not_read_in_simulation" })
        } else {
            json!({ "matched": matched, "field": rnode.params.get("field").cloned().unwrap_or(Value::Null) })
        };
        steps.push(SimStep {
            node_id: node.id.clone(),
            node_type: node.node_type.clone(),
            status: if node.node_type == "decision.matches" {
                "preview".into()
            } else {
                "would_run".into()
            },
            iteration,
            detail: Some(output.clone()),
        });
        cursor.record_node(&node.id, output);
        cursor.fire_all_outgoing(doc, &node.id);
        return SimFlow::Continue;
    }
    if matches!(executor, Some(ExecutorPath::Trigger)) {
        steps.push(SimStep {
            node_id: node.id.clone(),
            node_type: node.node_type.clone(),
            status: "skipped".into(),
            iteration,
            detail: Some(json!({ "reason": "trigger_is_an_entry_not_a_step" })),
        });
        return SimFlow::Continue;
    }
    if matches!(executor, Some(ExecutorPath::Ai(_))) {
        let requirement = node_registry::get(&node.node_type);
        let surface = match node.node_type.as_str() {
            "decision.ask" => params
                .get("surface")
                .and_then(Value::as_str)
                .map(str::to_string),
            "ai.completion" => Some(
                params
                    .get("surface")
                    .and_then(Value::as_str)
                    .unwrap_or("general_chat")
                    .to_string(),
            ),
            "ai.transcription" => Some("transcription".to_string()),
            _ => None,
        };
        let detail = json!({
            "surface": surface,
            "preview": true,
            "notCalled": true,
            "explicitlyRequested": ctx.include_ai,
            "idempotent": requirement.map(|r| r.idempotent).unwrap_or(false),
            "note": "simulation never calls a model; run the workflow or call the node separately to execute AI steps",
        });
        steps.push(SimStep {
            node_id: node.id.clone(),
            node_type: node.node_type.clone(),
            status: "preview_ai".into(),
            iteration,
            detail: Some(detail.clone()),
        });
        ai_steps.push(json!({
            "nodeId": node.id,
            "nodeType": node.node_type,
            "surface": surface,
            "notCalled": true,
        }));
        cursor.record_node(
            &node.id,
            json!({ "available": false, "preview": true, "error": "preview_ai_not_called" }),
        );
        cursor.fire_all_outgoing(doc, &node.id);
        return SimFlow::Continue;
    }
    // Control flow nodes.
    match node.node_type.as_str() {
        FLOW_STOP | FLOW_FAIL | FLOW_ABANDON => {
            let status = if node.node_type == FLOW_STOP {
                "terminal"
            } else {
                "terminal_failed"
            };
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: status.into(),
                iteration,
                detail: Some(json!({
                    "outcome": if node.node_type == FLOW_STOP { "succeeded" } else if node.node_type == FLOW_FAIL { "failed" } else { "abandoned" },
                    "reason": params.get("reason").cloned().unwrap_or(Value::Null),
                })),
            });
            cursor.record_node(&node.id, json!({}));
            // Terminal ends the simulation: mark executed and fire nothing.
            return SimFlow::Terminal;
        }
        FLOW_BRANCH => {
            let condition = params
                .get("condition")
                .and_then(Value::as_str)
                .unwrap_or("");
            let holds = cursor
                .outputs
                .get(condition)
                .and_then(|o| o.get("matched"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let label = if holds {
                params
                    .get("trueLabel")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_TRUE_LABEL)
            } else {
                params
                    .get("falseLabel")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_FALSE_LABEL)
            };
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: "would_run".into(),
                iteration,
                detail: Some(json!({ "branch": label, "condition": condition, "matched": holds })),
            });
            cursor.record_node(&node.id, json!({ "branch": label }));
            cursor.fire_labelled(doc, &node.id, &[label]);
            return SimFlow::Continue;
        }
        FLOW_SWITCH => {
            let value_ref = params.get("value").and_then(Value::as_str).unwrap_or("");
            let matched = cursor
                .outputs
                .get(value_ref)
                .and_then(|o| o.get("value"))
                .cloned()
                .unwrap_or(Value::Null);
            let cases: Vec<String> = params
                .get("cases")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let label = matched
                .as_str()
                .filter(|c| cases.iter().any(|x| x == c))
                .map(str::to_string)
                .or_else(|| {
                    params
                        .get("defaultLabel")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: "would_run".into(),
                iteration,
                detail: Some(json!({ "value": matched, "case": label })),
            });
            cursor.record_node(&node.id, json!({ "case": label }));
            if let Some(label) = label {
                cursor.fire_labelled(doc, &node.id, &[label.as_str()]);
            } else {
                warnings.push(format!(
                    "{}: no switch case matched and no defaultLabel",
                    node.id
                ));
            }
            return SimFlow::Continue;
        }
        FLOW_JOIN | FLOW_PARALLEL | "flow.errorHandler" | "flow.retry" => {
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: "would_run".into(),
                iteration,
                detail: Some(json!({ "params": params })),
            });
            cursor.record_node(&node.id, json!({}));
            cursor.fire_all_outgoing(doc, &node.id);
            return SimFlow::Continue;
        }
        HUMAN_TASK => {
            match HumanTaskSpec::from_params(&params) {
                Ok(spec) => {
                    let mut preview = workflow_tasks::preview_task(&spec, ctx.now);
                    if let Some(obj) = preview.as_object_mut() {
                        obj.insert("nodeId".into(), json!(node.id));
                        if let Some(i) = iteration {
                            obj.insert("iteration".into(), json!(i));
                        }
                    }
                    human_tasks.push(preview.clone());
                    steps.push(SimStep {
                        node_id: node.id.clone(),
                        node_type: node.node_type.clone(),
                        status: "would_pause_task".into(),
                        iteration,
                        detail: Some(preview),
                    });
                }
                Err(error) => {
                    steps.push(SimStep {
                        node_id: node.id.clone(),
                        node_type: node.node_type.clone(),
                        status: "failed".into(),
                        iteration,
                        detail: Some(json!({ "error": error.to_string() })),
                    });
                    return sim_failure_flow(
                        doc,
                        cursor,
                        &rnode,
                        json!({ "error": error.to_string(), "errorCode": "human_task_invalid" }),
                    );
                }
            }
            cursor.record_node(&node.id, json!({ "preview": true, "status": "completed" }));
            cursor.fire_all_outgoing(doc, &node.id);
            return SimFlow::Continue;
        }
        FLOW_FOREACH => {
            let collection = params.get("collection");
            let items = match collection {
                Some(Value::Array(items)) => items.clone(),
                Some(Value::String(name)) => cursor
                    .outputs
                    .get(name)
                    .map(collection_items_sim)
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let execution_cap = params
                .get("maxItems")
                .and_then(Value::as_i64)
                .unwrap_or(workflow_document::DEFAULT_FOREACH_CAP);
            if items.len() as i64 > execution_cap {
                let error = format!(
                    "collection has {} items, above the cap {execution_cap}",
                    items.len()
                );
                steps.push(SimStep {
                    node_id: node.id.clone(),
                    node_type: node.node_type.clone(),
                    status: "failed".into(),
                    iteration,
                    detail: Some(json!({ "error": error, "errorCode": "foreach_over_cap" })),
                });
                cursor.record_node(&node.id, json!({ "error": error }));
                return SimFlow::Terminal;
            }
            let preview_cap = items.len().min(20);
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: "would_run".into(),
                iteration,
                detail: Some(json!({
                    "collection": collection.cloned().unwrap_or(Value::Null),
                    "items": items.len(),
                    "previewedItems": preview_cap,
                    "note": "each item executes separately; the preview expands at most 20",
                })),
            });
            if !items.is_empty() {
                let body = doc.foreach_body(&node.id);
                let body_doc = body_document_for_sim(doc, &body);
                for (i, item) in items.iter().take(preview_cap).enumerate() {
                    let mut sub = WorkflowCursor::start();
                    sub.outputs = cursor.outputs.clone();
                    sub.inputs = ctx.inputs.clone();
                    sub.outputs.insert("item".to_string(), item.clone());
                    sub.outputs
                        .insert(node.id.clone(), json!({ "item": item, "index": i }));
                    let mut inner_guard = 0;
                    while let Some(body_node) = sub.next_ready(&body_doc).cloned() {
                        inner_guard += 1;
                        if inner_guard > 300 {
                            warnings.push(format!("{}: foreach body preview truncated", node.id));
                            break;
                        }
                        let flow = simulate_node(
                            ctx,
                            &body_doc,
                            &mut sub,
                            &body_node,
                            Some(i as i32),
                            steps,
                            effects,
                            human_tasks,
                            ai_steps,
                            warnings,
                        );
                        if flow == SimFlow::Terminal {
                            return SimFlow::Terminal;
                        }
                    }
                }
            }
            cursor.record_node(
                &node.id,
                json!({ "processed": items.len(), "preview": true }),
            );
            cursor.fire_all_outgoing(doc, &node.id);
            return SimFlow::Continue;
        }
        other if workflow_document::is_parking_node(other) => {
            let waits = match other {
                FLOW_DELAY => json!({ "kind": "delay", "duration": params.get("duration") }),
                FLOW_WAIT_UNTIL => json!({ "kind": "waitUntil", "at": params.get("at") }),
                FLOW_DEADLINE => {
                    json!({ "kind": "deadline", "until": params.get("until"), "onExpiry": params.get("onExpiry") })
                }
                FLOW_WAIT_FOR | FLOW_WAIT_FOR_ALL => {
                    json!({ "kind": other, "eventTypes": params.get("eventTypes"), "timeout": params.get("timeout") })
                }
                FLOW_AWAIT_APPROVAL => {
                    json!({ "kind": "awaitApproval", "approvers": params.get("approvers"), "timeout": params.get("timeout"), "onExpiry": params.get("onExpiry") })
                }
                _ => json!({ "kind": other }),
            };
            steps.push(SimStep {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
                status: "would_wait".into(),
                iteration,
                detail: Some(waits),
            });
            cursor.record_node(&node.id, json!({ "preview": true }));
            cursor.fire_all_outgoing(doc, &node.id);
            return SimFlow::Continue;
        }
        _ => {}
    }
    // Action / domain / plugin nodes: planned effect, no execution.
    let idempotent = node_registry::get(&node.node_type)
        .map(|d| d.idempotent)
        .unwrap_or(false);
    let effect = json!({
        "nodeId": node.id,
        "nodeType": node.node_type,
        "iteration": iteration,
        "params": params,
        "idempotent": idempotent,
        "performed": false,
    });
    effects.push(effect.clone());
    steps.push(SimStep {
        node_id: node.id.clone(),
        node_type: node.node_type.clone(),
        status: "would_run".into(),
        iteration,
        detail: Some(json!({ "plannedEffect": effect })),
    });
    cursor.record_node(&node.id, json!({ "preview": true }));
    cursor.fire_all_outgoing(doc, &node.id);
    let _ = ERROR_LABEL;
    SimFlow::Continue
}

/// Applies the node's `onError` policy to a simulated failure, matching the
/// worker: halt stops the walk, continue fires every outgoing edge, and
/// route fires only the `error` edge.
fn sim_failure_flow(
    doc: &WorkflowDocument,
    cursor: &mut WorkflowCursor,
    node: &WorkflowNode,
    failure_output: Value,
) -> SimFlow {
    cursor.record_node(&node.id, failure_output);
    match node.on_error() {
        workflow_document::OnError::Halt => SimFlow::Terminal,
        workflow_document::OnError::Continue => {
            cursor.fire_all_outgoing(doc, &node.id);
            SimFlow::Continue
        }
        workflow_document::OnError::Route => {
            cursor.fire_labelled(doc, &node.id, &[ERROR_LABEL]);
            SimFlow::Continue
        }
    }
}

fn collection_items_sim(output: &Value) -> Vec<Value> {
    if let Some(items) = output.get("items").and_then(Value::as_array) {
        return items.clone();
    }
    if let Some(items) = output.get("value").and_then(Value::as_array) {
        return items.clone();
    }
    output.as_array().cloned().unwrap_or_default()
}

fn body_document_for_sim(
    doc: &WorkflowDocument,
    body: &std::collections::BTreeSet<String>,
) -> WorkflowDocument {
    WorkflowDocument {
        version: doc.version.clone(),
        nodes: doc
            .nodes
            .iter()
            .filter(|n| body.contains(&n.id))
            .cloned()
            .collect(),
        edges: doc
            .edges
            .iter()
            .filter(|e| body.contains(&e.from) && body.contains(&e.to))
            .cloned()
            .collect(),
        loop_max_depth: doc.loop_max_depth,
        inputs: doc.inputs.clone(),
        execution_mode: doc.execution_mode,
        subject_kinds: doc.subject_kinds.clone(),
        duplicate_policy: doc.duplicate_policy,
        allow_new_subject: doc.allow_new_subject,
    }
}

fn lookup_path(value: &Value, path: &str) -> Value {
    let mut current = value;
    for segment in path.split('.').filter(|s| !s.is_empty()) {
        match current.get(segment) {
            Some(next) => current = next,
            None => return Value::Null,
        }
    }
    current.clone()
}

fn lookup_required(value: &Value, path: &str) -> Result<Value, String> {
    let mut current = value;
    for segment in path.split('.').filter(|s| !s.is_empty()) {
        current = current
            .get(segment)
            .ok_or_else(|| format!("path {path:?} has no field {segment:?}"))?;
    }
    Ok(current.clone())
}

fn resolve_sim_params(
    ctx: &SimContext,
    cursor: &WorkflowCursor,
    params: &Value,
) -> Result<Value, String> {
    if node_registry::is_param_ref(params) {
        let parsed = node_registry::parse_param_ref(params)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "malformed $ref".to_string())?;
        return match parsed {
            ParamRef::Node { node, path } => {
                let out = cursor
                    .outputs
                    .get(node)
                    .ok_or_else(|| format!("node {node:?} has not run yet"))?;
                lookup_required(out, path)
            }
            ParamRef::Inputs { path } => {
                let key = path.split('.').next().unwrap_or(path);
                let root = ctx
                    .inputs
                    .get(key)
                    .ok_or_else(|| format!("input {key:?} is not set"))?;
                let tail = path.strip_prefix(key).unwrap_or("").trim_start_matches('.');
                if tail.is_empty() {
                    Ok(root.clone())
                } else {
                    lookup_required(root, tail)
                }
            }
            ParamRef::Event { path } => lookup_required(&ctx.event, path),
            ParamRef::Subject { path } => lookup_required(&ctx.subject, path),
        };
    }
    match params {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), resolve_sim_params(ctx, cursor, v)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => items
            .iter()
            .map(|v| resolve_sim_params(ctx, cursor, v))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        other => Ok(other.clone()),
    }
}

fn sim_value(node: &WorkflowNode, ctx: &SimContext, cursor: &WorkflowCursor) -> Value {
    match node.node_type.as_str() {
        "value.literal" => {
            json!({ "value": node.params.get("value").cloned().unwrap_or(Value::Null) })
        }
        "value.reference" => {
            let target = node
                .params
                .get("node")
                .and_then(Value::as_str)
                .unwrap_or("");
            let path = node
                .params
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("");
            let root = match target {
                "event" => Some(ctx.event.clone()),
                "subject" => Some(ctx.subject.clone()),
                "inputs" => Some(Value::Object(
                    ctx.inputs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                )),
                "nodes" => Some(Value::Object(
                    cursor
                        .outputs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                )),
                _ => cursor.outputs.get(target).cloned(),
            };
            match root {
                Some(root) => match lookup_required(&root, path) {
                    Ok(value) => json!({ "value": value, "path": path }),
                    Err(error) => json!({ "__error": error }),
                },
                None => json!({ "__error": format!("node {target:?} has not run") }),
            }
        }
        "value.math" => {
            let left = node.params.get("left").and_then(Value::as_f64);
            let right = node.params.get("right").and_then(Value::as_f64);
            let op = node.params.get("operator").and_then(Value::as_str);
            match (left, right, op) {
                (Some(l), Some(r), Some("+")) => json!({ "value": l + r }),
                (Some(l), Some(r), Some("-")) => json!({ "value": l - r }),
                (Some(l), Some(r), Some("*")) => json!({ "value": l * r }),
                (Some(l), Some(r), Some("/")) if r != 0.0 => json!({ "value": l / r }),
                _ => {
                    json!({ "__error": "value.math operands/operator are invalid or divide by zero" })
                }
            }
        }
        "value.template" => {
            let template = node
                .params
                .get("template")
                .and_then(Value::as_str)
                .unwrap_or("");
            let fields = node
                .params
                .get("fields")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut text = template.to_string();
            for (key, value) in fields.as_object().into_iter().flatten() {
                let rendered = match value {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                text = text.replace(&format!("{{{key}}}"), &rendered);
            }
            json!({ "text": text })
        }
        _ => json!({ "__error": "unknown value node" }),
    }
}

fn sim_field(node: &WorkflowNode, ctx: &SimContext, cursor: &WorkflowCursor) -> Value {
    let field = node
        .params
        .get("field")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(rest) = field.strip_prefix("event.") {
        return lookup_path(&ctx.event, rest);
    }
    if let Some(rest) = field.strip_prefix("subject.") {
        return lookup_path(&ctx.subject, rest);
    }
    if let Some(rest) = field.strip_prefix("inputs.") {
        let key = rest.split('.').next().unwrap_or(rest);
        let root = ctx.inputs.get(key).cloned();
        return root
            .map(|v| {
                let tail = rest.strip_prefix(key).unwrap_or("").trim_start_matches('.');
                if tail.is_empty() {
                    v
                } else {
                    lookup_path(&v, tail)
                }
            })
            .unwrap_or(Value::Null);
    }
    if let Some(rest) = field.strip_prefix("nodes.") {
        let (id, path) = rest.split_once('.').unwrap_or((rest, ""));
        return cursor
            .outputs
            .get(id)
            .map(|o| lookup_path(o, path))
            .unwrap_or(Value::Null);
    }
    // Mirror the worker's `condition_value`: `ticket.` and `client.` always
    // resolve as entity prefixes, and the run's subject kind is the event
    // entity for a manual/simulated run (`manual_event` carries it).
    let event_entity = ctx
        .event
        .get("subject_kind")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(rest) = field
        .strip_prefix("ticket.")
        .or_else(|| field.strip_prefix("client."))
        .or_else(|| {
            (!event_entity.is_empty())
                .then(|| field.strip_prefix(event_entity))
                .flatten()
                .and_then(|rest| rest.strip_prefix('.'))
        })
    {
        let from_event = lookup_path(&ctx.event, rest);
        if !from_event.is_null() {
            return from_event;
        }
        return lookup_path(&ctx.subject, rest);
    }
    lookup_path(&ctx.event, field)
}

fn sim_condition(node: &WorkflowNode, ctx: &SimContext, cursor: &WorkflowCursor) -> bool {
    let lhs = sim_field(node, ctx, cursor);
    let rhs = node.params.get("value").cloned().unwrap_or(Value::Null);
    let numeric = |v: &Value| -> Option<f64> {
        match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    };
    let instant = |v: &Value| -> Option<DateTime<Utc>> {
        v.as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc))
    };
    match node.node_type.as_str() {
        "condition.else" => true,
        "field.equals" => lhs == rhs,
        "field.notEquals" => lhs != rhs,
        "field.contains" => {
            let needle = node
                .params
                .get("needle")
                .and_then(Value::as_str)
                .unwrap_or("");
            let text = match &lhs {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            text.to_lowercase().contains(&needle.to_lowercase())
        }
        "field.isEmpty" => match lhs {
            Value::Null => true,
            Value::String(s) => s.is_empty(),
            Value::Array(a) => a.is_empty(),
            Value::Object(o) => o.is_empty(),
            _ => false,
        },
        "number.gt" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(a, b)| a > b)
            .unwrap_or(false),
        "number.gte" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(a, b)| a >= b)
            .unwrap_or(false),
        "number.lt" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(a, b)| a < b)
            .unwrap_or(false),
        "number.lte" => numeric(&lhs)
            .zip(numeric(&rhs))
            .map(|(a, b)| a <= b)
            .unwrap_or(false),
        "number.between" => match (
            numeric(&lhs),
            node.params.get("min").and_then(Value::as_f64),
            node.params.get("max").and_then(Value::as_f64),
        ) {
            (Some(v), Some(min), Some(max)) => v >= min && v <= max,
            _ => false,
        },
        "date.isBefore" => {
            let bound = node.params.get("at").cloned().unwrap_or(rhs);
            matches!((instant(&lhs), instant(&bound)), (Some(a), Some(b)) if a < b)
        }
        "date.isAfter" => {
            let bound = node.params.get("at").cloned().unwrap_or(rhs);
            matches!((instant(&lhs), instant(&bound)), (Some(a), Some(b)) if a > b)
        }
        "date.isOverdue" => matches!(instant(&lhs), Some(a) if a < ctx.now),
        "date.withinLast" => {
            matches!(instant(&lhs), Some(a) if a <= ctx.now && ctx.now - a <= chrono::Duration::seconds(parse_duration_sim(node.params.get("window").and_then(Value::as_str).unwrap_or(""))))
        }
        "list.contains" => lhs.as_array().map(|a| a.contains(&rhs)).unwrap_or(false),
        "list.length.gte" => lhs
            .as_array()
            .map(|a| {
                a.len() as i64
                    >= node
                        .params
                        .get("length")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
            })
            .unwrap_or(false),
        "list.isEmpty" => lhs.as_array().map(|a| a.is_empty()).unwrap_or(false),
        _ => false,
    }
}

fn parse_duration_sim(raw: &str) -> i64 {
    let raw = raw.trim();
    if let Ok(n) = raw.parse::<i64>() {
        return n;
    }
    let Some((digits, unit)) = raw.split_at_checked(raw.len().saturating_sub(1)) else {
        return 0;
    };
    let Ok(n) = digits.parse::<i64>() else {
        return 0;
    };
    match unit {
        "s" => n,
        "m" => n.checked_mul(60).unwrap_or(0),
        "h" => n.checked_mul(3_600).unwrap_or(0),
        "d" => n.checked_mul(86_400).unwrap_or(0),
        "w" => n.checked_mul(604_800).unwrap_or(0),
        _ => 0,
    }
}

/// Validated input default helper for the simulation route: fills required
/// definitions with preview placeholders only when a value is missing? No —
/// the route validates inputs first with `validate_inputs`; this helper
/// describes the form the simulation expects for a blank/partial preview.
pub fn input_preview(defs: &[WorkflowInputDef]) -> Vec<Value> {
    defs.iter()
        .map(|def| {
            json!({
                "key": def.key,
                "label": def.label,
                "type": def.kind.as_str(),
                "required": def.required,
                "options": def.options,
                "default": def.default,
            })
        })
        .collect()
}

/// Convenience for callers checking whether a def is a known input type.
pub fn input_type_name(kind: WorkflowInputType) -> &'static str {
    kind.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_document::DOCUMENT_VERSION;

    #[test]
    fn simulation_reports_ai_and_human_steps_without_side_effects() {
        let doc = WorkflowDocument::parse(&json!({
            "version": DOCUMENT_VERSION,
            "execution_mode": "ai_augmented",
            "inputs": [{ "key": "period", "type": "text", "required": true }],
            "nodes": [
                {
                    "id": "cond",
                    "node_type": "field.equals",
                    "params": { "field": "inputs.period", "value": "2026-01" }
                },
                {
                    "id": "ask",
                    "node_type": "decision.ask",
                    "params": {
                        "surface": "decision_ticket_triage",
                        "questionSet": { "source": "workflow" },
                        "onError": "route"
                    }
                },
                {
                    "id": "task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Review the month close",
                        "assignee": { "kind": "any" },
                        "expiresIn": "48h"
                    }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "cond", "to": "ask" },
                { "from": "ask", "to": "task" },
                { "from": "ask", "to": "stop", "label": "error" },
                { "from": "task", "to": "stop" }
            ]
        }))
        .expect("document validates");
        let mut inputs = BTreeMap::new();
        inputs.insert("period".to_string(), json!("2026-01"));
        let out = simulate(
            &doc,
            &json!({}),
            &json!({}),
            &inputs,
            false,
            chrono::Utc::now(),
        );
        assert_eq!(out.mode, "ai_augmented");
        assert!(out.uses_ai);
        // The AI step is previewed and never called.
        assert_eq!(out.ai_steps.len(), 1);
        assert_eq!(out.ai_steps[0]["notCalled"], json!(true));
        assert!(out
            .steps
            .iter()
            .any(|s| s.node_id == "ask" && s.status == "preview_ai"));
        // The human task is previewed, not created.
        assert_eq!(out.human_tasks.len(), 1);
        assert_eq!(out.human_tasks[0]["title"], json!("Review the month close"));
        assert!(out
            .steps
            .iter()
            .any(|s| s.node_id == "task" && s.status == "would_pause_task"));
        assert!(out.steps.iter().any(|s| s.node_id == "stop"));
    }

    #[test]
    fn deterministic_workflows_report_no_ai_and_plan_effects_only() {
        let doc = WorkflowDocument::parse(&json!({
            "version": DOCUMENT_VERSION,
            "nodes": [
                {
                    "id": "update",
                    "node_type": "ticket.update",
                    "params": { "fields": { "priority": "p2" } }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [{ "from": "update", "to": "stop" }]
        }))
        .expect("document validates");
        assert_eq!(doc.effective_execution_mode().as_str(), "deterministic");
        let out = simulate(
            &doc,
            &json!({}),
            &json!({}),
            &BTreeMap::new(),
            false,
            chrono::Utc::now(),
        );
        assert_eq!(out.mode, "deterministic");
        assert!(!out.uses_ai);
        assert!(out.ai_steps.is_empty());
        assert_eq!(out.effects.len(), 1);
        assert_eq!(out.effects[0]["nodeId"], json!("update"));
    }
    #[test]
    fn simulation_matches_entity_prefixes_and_numeric_contains() {
        let doc = WorkflowDocument::parse(&json!({
            "version": DOCUMENT_VERSION,
            "nodes": [
                {
                    "id": "title",
                    "node_type": "field.equals",
                    "params": { "field": "ticket.title", "value": "Urgent" }
                },
                {
                    "id": "count",
                    "node_type": "field.contains",
                    "params": { "field": "event.count", "needle": "2" }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "title", "to": "count" },
                { "from": "count", "to": "stop" }
            ]
        }))
        .expect("document validates");
        let out = simulate(
            &doc,
            &json!({ "count": 123 }),
            &json!({ "title": "Urgent" }),
            &BTreeMap::new(),
            false,
            chrono::Utc::now(),
        );
        let title = out.steps.iter().find(|s| s.node_id == "title").unwrap();
        assert_eq!(title.detail.as_ref().unwrap()["matched"], json!(true));
        let count = out.steps.iter().find(|s| s.node_id == "count").unwrap();
        assert_eq!(count.detail.as_ref().unwrap()["matched"], json!(true));
    }

    #[test]
    fn simulation_rejects_foreach_above_execution_cap() {
        let doc = WorkflowDocument::parse(&json!({
            "version": DOCUMENT_VERSION,
            "nodes": [
                {
                    "id": "items",
                    "node_type": "value.literal",
                    "params": { "value": ["a", "b"] }
                },
                {
                    "id": "f",
                    "node_type": "flow.foreach",
                    "params": { "collection": "items", "maxItems": 1 }
                },
                { "id": "update", "node_type": "ticket.update", "params": { "fields": { "priority": "p2" } } },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [
                { "from": "items", "to": "f" },
                { "from": "f", "to": "update", "label": "body" },
                { "from": "update", "to": "stop" },
                { "from": "f", "to": "stop" }
            ]
        }))
        .expect("document validates");
        let out = simulate(
            &doc,
            &json!({}),
            &json!({}),
            &BTreeMap::new(),
            false,
            chrono::Utc::now(),
        );
        let f = out.steps.iter().find(|s| s.node_id == "f").unwrap();
        assert_eq!(f.status, "failed");
        assert_eq!(
            f.detail.as_ref().unwrap()["errorCode"],
            json!("foreach_over_cap")
        );
        assert!(out.effects.is_empty(), "body never ran");
    }
}
