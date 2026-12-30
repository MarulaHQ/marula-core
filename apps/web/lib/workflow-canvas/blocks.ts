// Template nodes / blocks for the workflow canvas (issue #539).
//
// Purpose: curated drag-and-drop partial workflows built from live executable
// registry nodes. A block expands into ordinary WorkflowDocument nodes/edges —
// no second document format, no hidden execution semantics. The canvas
// renames ids uniquely on insertion and can auto-wire a selected step to the
// block entry.

import type { WorkflowEdgeDoc, WorkflowNodeDoc } from "./document";

export interface BlockNodeSeed {
  localId: string;
  nodeType: string;
  params: Record<string, unknown>;
}

export interface BlockEdgeSeed {
  from: string;
  to: string;
  label?: string;
}

export interface WorkflowBlock {
  id: string;
  label: string;
  description: string;
  category: "people" | "data" | "flow" | "ai";
  keywords: string[];
  entry: string;
  exit: string;
  nodes: BlockNodeSeed[];
  edges: BlockEdgeSeed[];
}

export const WORKFLOW_BLOCKS: WorkflowBlock[] = [
  {
    id: "data-template-notification",
    label: "Notify the team with a data template",
    description: "Compose a message from named data fields, then send it as an in-product notification.",
    category: "data",
    keywords: ["notification", "template", "message", "data", "team"],
    entry: "message",
    exit: "send",
    nodes: [
      {
        localId: "message",
        nodeType: "value.template",
        params: {
          template: "Hello {client.name}, we have received your ticket {ticket.number} and will follow up shortly.",
          fields: { "client.name": "there", "ticket.number": "request" },
        },
      },
      {
        localId: "send",
        nodeType: "notification.send",
        params: {
          userIds: ["00000000-0000-0000-0000-000000000001"],
          kind: "ticket_update",
          title: "We received a new ticket",
          body: { $ref: { node: "message", path: "text" } },
        },
      },
    ],
    edges: [{ from: "message", to: "send" }],
  },
  {
    id: "notify-team",
    label: "Send an in-product notification",
    description: "Notify staff members in Marula. Replace the placeholder user with a real team member or role recipient.",
    category: "people",
    keywords: ["notification", "notify", "people", "staff", "alert"],
    entry: "notify",
    exit: "notify",
    nodes: [
      {
        localId: "notify",
        nodeType: "notification.send",
        params: {
          userIds: ["00000000-0000-0000-0000-000000000001"],
          kind: "ticket_update",
          title: "Workflow update",
          body: "A workflow step needs your attention.",
        },
      },
    ],
    edges: [],
  },
  {
    id: "human-task",
    label: "Ask a person to do something",
    description: "Pause the run and assign a person work with instructions and evidence.",
    category: "people",
    keywords: ["task", "human", "assign", "person", "work", "evidence"],
    entry: "task",
    exit: "task",
    nodes: [
      {
        localId: "task",
        nodeType: "human.task",
        params: {
          title: "Review and complete the work",
          instructions: "Check the details and record what you did.",
          assignee: { kind: "any" },
          expiresIn: "24h",
          onExpiry: "continue",
        },
      },
    ],
    edges: [],
  },
  {
    id: "approval-gate",
    label: "Wait for approval",
    description: "Pause the run until named approvers approve or decline the proposal.",
    category: "people",
    keywords: ["approval", "approve", "gate", "people"],
    entry: "approval",
    exit: "approval",
    nodes: [
      {
        localId: "approval",
        nodeType: "flow.awaitApproval",
        params: {
          approvers: ["00000000-0000-0000-0000-000000000001"],
          timeout: "24h",
          onExpiry: "continue",
          prompt: "Please review this workflow step.",
        },
      },
    ],
    edges: [],
  },
  {
    id: "wait-follow-up",
    label: "Wait, then ask a person to follow up",
    description: "Park for a duration, then create a human task for a follow-up.",
    category: "flow",
    keywords: ["wait", "delay", "follow up", "reminder", "task"],
    entry: "delay",
    exit: "followup",
    nodes: [
      { localId: "delay", nodeType: "flow.delay", params: { duration: "1d" } },
      {
        localId: "followup",
        nodeType: "human.task",
        params: {
          title: "Follow up",
          instructions: "Check whether the earlier message was answered.",
          assignee: { kind: "any" },
          expiresIn: "24h",
          onExpiry: "continue",
        },
      },
    ],
    edges: [{ from: "delay", to: "followup" }],
  },
  {
    id: "branch-if-this",
    label: "If this, then that branch",
    description: "Test a field value, then split the run into true and false paths.",
    category: "flow",
    keywords: ["if", "condition", "branch", "true", "false", "logic"],
    entry: "check",
    exit: "branch",
    nodes: [
      { localId: "check", nodeType: "field.equals", params: { field: "priority", value: "p1" } },
      { localId: "branch", nodeType: "flow.branch", params: { condition: "check" } },
    ],
    edges: [{ from: "check", to: "branch" }],
  },
  {
    id: "ai-triage-review",
    label: "AI draft or classify, then human review",
    description: "Ask an AI decision surface and require a person to review the answer before acting.",
    category: "ai",
    keywords: ["ai", "triage", "classify", "draft", "review", "decision"],
    entry: "triage",
    exit: "review",
    nodes: [
      {
        localId: "triage",
        nodeType: "decision.ask",
        params: {
          surface: "decision_ticket_triage",
          questionSet: { source: "surface_config" },
          subject: { entityType: "ticket" },
        },
      },
      {
        localId: "review",
        nodeType: "human.task",
        params: {
          title: "Review the AI suggestion",
          instructions: "Check the suggested answer and correct it if needed.",
          assignee: { kind: "any" },
          expiresIn: "24h",
          onExpiry: "continue",
        },
      },
    ],
    edges: [{ from: "triage", to: "review" }],
  },
];

export interface MaterializedBlock {
  nodes: WorkflowNodeDoc[];
  edges: WorkflowEdgeDoc[];
  entryId: string;
  exitId: string;
  idMap: Record<string, string>;
}

function rewriteRefs(value: unknown, idMap: Record<string, string>): unknown {
  if (Array.isArray(value)) return value.map((v) => rewriteRefs(v, idMap));
  if (value !== null && typeof value === "object") {
    const obj = value as Record<string, unknown>;
    if (obj.$ref !== null && typeof obj.$ref === "object" && !Array.isArray(obj.$ref)) {
      const ref = obj.$ref as Record<string, unknown>;
      const target = typeof ref.node === "string" ? idMap[ref.node] : undefined;
      return { ...obj, $ref: { ...ref, ...(target ? { node: target } : {}) } };
    }
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(obj)) out[k] = rewriteRefs(v, idMap);
    return out;
  }
  return value;
}

/** Expands a block into uniquely named nodes/edges with internal $refs and
 * control node references rewritten. */
export function materializeBlock(
  block: WorkflowBlock,
  existingIds: ReadonlySet<string>,
  seed = Math.random().toString(36).slice(2, 6),
): MaterializedBlock {
  const idMap: Record<string, string> = {};
  for (const node of block.nodes) {
    let candidate = `${node.localId}_${seed}`;
    let i = 1;
    while (existingIds.has(candidate)) {
      candidate = `${node.localId}_${seed}_${i++}`;
    }
    idMap[node.localId] = candidate;
  }
  return {
    nodes: block.nodes.map((n) => {
      const params = rewriteRefs(n.params, idMap) as Record<string, unknown>;
      if (n.nodeType === "flow.branch" && typeof params.condition === "string" && idMap[params.condition]) {
        params.condition = idMap[params.condition];
      }
      if (n.nodeType === "flow.switch" && typeof params.value === "string" && idMap[params.value]) {
        params.value = idMap[params.value];
      }
      return { id: idMap[n.localId]!, node_type: n.nodeType, params };
    }),
    edges: block.edges.map((e) => ({
      from: idMap[e.from]!,
      to: idMap[e.to]!,
      ...(e.label ? { label: e.label } : {}),
    })),
    entryId: idMap[block.entry]!,
    exitId: idMap[block.exit]!,
    idMap,
  };
}
