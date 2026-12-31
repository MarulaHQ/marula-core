"use client";
// Workflow canvas — the power tier (Wave 43 lane 16, `p43-workflow-canvas`).
//
// Purpose: a node/edge editor over the SAME rule row the simple-tier rule
// builder edits (ADR 0016 decision 3). It edits `definition` — the multi-step
// workflow document the executor runs (`core-domain::workflow_document`) — using
// `@xyflow/react` for the graph substrate and the lane-13 registry for
// everything a node is: the palette, the per-node schema behind the properties
// panel, and the node family. A trigger is not a node (the document refuses
// one); it lives on the rule row and is shown as the entry.
//
// Composed from the design reference of record: the committed pack's
// `workflow-builder.html` (states W01–W09) supplies the shape — header, dotted
// canvas, node cards, inspector, library, validation strip, steps view — but
// every colour is a `--m-*` token (canvas.css), and the controls are
// `packages/ui` primitives. Non-purpose: no second component system, no script
// node, no second way to test (the rule dry-run is reused).
import {
  Background,
  BackgroundVariant,
  Controls,
  Handle,
  MarkerType,
  MiniMap,
  Panel,
  Position,
  ReactFlow,
  ReactFlowProvider,
  addEdge,
  useEdgesState,
  useNodesInitialized,
  useNodesState,
  useReactFlow,
  type Connection,
  type Edge,
  type Node,
  type NodeProps,
  type NodeTypes,
  type ReactFlowInstance,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { Badge, Button, EmptyState, Spinner, useFocusTrap } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, useRequireAuth } from "../../../lib/api";
import {
  fetchCatalogue,
  listWorkflowDocuments,
  getWorkflowDocument,
  createWorkflowDocument,
  updateWorkflowDocument,
  forkWorkflow,
  archiveWorkflow,
  restoreWorkflow,
  confirmWorkflowSetup,
  simulateWorkflow,
  getWorkflowCapabilities,
  listOrgUsers,
  listWorkflowRoles,
  runWorkflowDocument,
  type NodeCatalogueView,
  type OrgUserOption,
  type RegistryNodeView,
  type RoleOption,
  type WorkflowDocumentView,
} from "../../../lib/workflow-canvas/api";
import { materializeBlock, WORKFLOW_BLOCKS, type WorkflowBlock } from "../../../lib/workflow-canvas/blocks";
import { AdvancedView, BuildWithAiPanel, TemplateUpdatePanel } from "./StudioPanels";
import type { AuthorDraft } from "../ai-client";
import {
  emptyDocument,
  parseDocument,
  summariseParams,
  validateDocument,
  stableEdgeKey,
  edgeKey,
  type DocumentIssue,
  type WorkflowDocumentDoc,
  type WorkflowNodeDoc,
} from "../../../lib/workflow-canvas/document";
import { deriveDocumentFromRule, describeRule, type SimpleRule } from "../../../lib/workflow-canvas/derive";
import { layoutDocument, type NodePosition } from "../../../lib/workflow-canvas/layout";
import { schemaFields, seedParams, validateAgainstSchema, type JsonSchema } from "../../../lib/workflow-canvas/schema";
import "./canvas.css";

// --- React Flow node shape ---------------------------------------------------

interface StepNodeData extends Record<string, unknown> {
  nodeType: string;
  params: Record<string, unknown>;
  label: string;
  family: RegistryNodeView["family"];
  idempotent: boolean;
  invalid: boolean;
}

type StepNodeType = Node<StepNodeData, "step">;

const FAMILY_LABEL: Record<RegistryNodeView["family"], string> = {
  trigger: "Starts the workflow",
  decision: "Decision",
  condition: "Condition",
  action: "Action",
  control: "Flow",
  value: "Value",
};

const SUBJECT_OPTIONS: { id: string; label: string }[] = [
  { id: "ticket", label: "Tickets" },
  { id: "board", label: "Boards (no ticket)" },
  { id: "client", label: "Clients" },
  { id: "asset", label: "Assets" },
  { id: "user", label: "Users" },
  { id: "invoice", label: "Invoices" },
  { id: "contract", label: "Contracts" },
  { id: "organization", label: "Organization" },
];

const TRIGGER_OPTIONS: { id: string; label: string }[] = [
  { id: "ticket.created", label: "Ticket created" },
  { id: "ticket.updated", label: "Ticket updated" },
  { id: "ticket.assigned", label: "Ticket assigned" },
  { id: "client.created", label: "Client created" },
  { id: "trigger.schedule", label: "On a schedule" },
  { id: "trigger.manual", label: "Run manually from a record" },
];

/** Narrow canvases read top-to-bottom; desktop keeps the left-to-right spine. */
function layoutDirection(): "RIGHT" | "DOWN" {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return "RIGHT";
  return window.matchMedia("(max-width: 600px)").matches ? "DOWN" : "RIGHT";
}

/** Pixel padding for the two canvas shapes; the narrow shape leaves room for
 * the floating toolbar above the first node. */
function fitPadding() {
  if (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(max-width: 600px)").matches
  ) {
    return { top: 72, right: 12, bottom: 12, left: 12 };
  }
  return { top: 16, right: 16, bottom: 16, left: 16 };
}

/** Every dotted output field an upstream node declares (shallow + nested). */
function outputPaths(schema: Record<string, unknown> | undefined): string[] {
  const props = (schema as { properties?: Record<string, { properties?: Record<string, unknown> }> } | undefined)?.properties;
  if (!props) return [];
  const paths: string[] = [];
  for (const key of Object.keys(props)) {
    paths.push(key);
    const nested = props[key]?.properties;
    if (nested) {
      for (const child of Object.keys(nested)) paths.push(`${key}.${child}`);
    }
  }
  return paths;
}

/** One node card, built from the mockup's `.nd` anatomy + ui primitives. */
function StepNode({ data, selected }: NodeProps<StepNodeType>) {
  const summary = Object.keys(data.params).length
    ? summariseParams({ id: "", node_type: data.nodeType, params: data.params })
    : "";
  const trigger = data.family === "trigger";
  return (
    <div
      className={`wfnd${selected ? " sel" : ""}${data.invalid ? " invalid" : ""}`}
      aria-label={`Step: ${data.label}. ${FAMILY_LABEL[data.family]}.${data.invalid ? " Needs attention." : ""}`}
    >
      <Handle type="target" position={Position.Left} className="wf-handle" />
      <div className="wfnd-h">
        <span className={`wfnd-i${trigger ? " trig" : ""}`} aria-hidden="true">
          {data.family.slice(0, 1).toUpperCase()}
        </span>
        <div className="wfnd-t">
          <b>{data.label}</b>
          <span>
            {FAMILY_LABEL[data.family]}
            {!data.idempotent ? " · not safe to repeat" : ""}
          </span>
        </div>
        {data.invalid ? (
          <Badge tone="danger">Fix</Badge>
        ) : null}
      </div>
      {summary ? (
        <div className="wfnd-b">
          <span className="wfnd-outs">{summary}</span>
        </div>
      ) : null}
      <Handle type="source" position={Position.Right} className="wf-handle" />
    </div>
  );
}

const NODE_TYPES: NodeTypes = { step: StepNode };

// --- document ↔ React Flow ---------------------------------------------------

function positionsLookup(
  positions: Record<string, NodePosition>,
): (id: string) => NodePosition {
  return (id) => positions[id] ?? { x: 0, y: 0 };
}

function docToFlow(
  doc: WorkflowDocumentDoc,
  byId: Map<string, RegistryNodeView>,
  positionOf: (id: string) => NodePosition,
  issuesByNode: Map<string, string[]>,
): { nodes: StepNodeType[]; edges: Edge[] } {
  const nodes: StepNodeType[] = doc.nodes.map((n) => {
    const reg = byId.get(n.node_type);
    return {
      id: n.id,
      type: "step",
      position: positionOf(n.id),
      data: {
        nodeType: n.node_type,
        params: n.params,
        label: reg?.label ?? n.node_type,
        family: reg?.family ?? "action",
        idempotent: reg?.idempotent ?? true,
        invalid: (issuesByNode.get(n.id)?.length ?? 0) > 0,
      },
    };
  });
  const edges: Edge[] = doc.edges.map((e) => ({
    id: stableEdgeKey(e),
    source: e.from,
    target: e.to,
    label: e.label,
    markerEnd: { type: MarkerType.ArrowClosed, color: "var(--m-input)" },
    ariaLabel: e.label ? `Edge labelled ${e.label}` : "Edge",
  }));
  return { nodes, edges };
}

function flowToDoc(
  nodes: StepNodeType[],
  edges: Edge[],
  loopMaxDepth: number,
  extras?: Pick<WorkflowDocumentDoc, "inputs" | "execution_mode">,
): WorkflowDocumentDoc {
  const doc: WorkflowDocumentDoc = {
    version: "1",
    nodes: nodes.map<WorkflowNodeDoc>((n) => ({
      id: n.id,
      node_type: n.data.nodeType,
      params: n.data.params,
    })),
    edges: edges.map((e) => ({
      from: e.source,
      to: e.target,
      ...(typeof e.label === "string" && e.label ? { label: e.label } : {}),
    })),
    loop_max_depth: loopMaxDepth,
  };
  if (extras?.inputs !== undefined) doc.inputs = extras.inputs;
  if (extras?.execution_mode !== undefined) doc.execution_mode = extras.execution_mode;
  return doc;
}

interface Snapshot {
  nodes: StepNodeType[];
  edges: Edge[];
}

/** Fits the graph after React Flow has measured every node, so async layouts
 * on narrow canvases do not leave nodes past the right edge. */
function FitViewOnReady() {
  const { fitView } = useReactFlow();
  const initialized = useNodesInitialized();
  const done = useRef(false);
  useEffect(() => {
    if (!initialized || done.current) return;
    done.current = true;
    void fitView({ padding: fitPadding(), minZoom: 0.2, maxZoom: 1, duration: 0 });
  }, [initialized, fitView]);
  return null;
}

// --- the surface -------------------------------------------------------------

interface WorkflowCanvasProps {
  /** A simple rule to promote into the canvas, by id. */
  ruleId?: string;
  /** Open the Build with AI panel on load (header/gallery entry). */
  openAi?: boolean;
}

export default function WorkflowCanvas({ ruleId, openAi }: WorkflowCanvasProps) {
  const { status } = useRequireAuth();
  const [catalogue, setCatalogue] = useState<NodeCatalogueView | null>(null);
  const [documents, setDocuments] = useState<WorkflowDocumentView[]>([]);
  const [meta, setMeta] = useState<{
    id?: string;
    name: string;
    trigger: string;
    revision: number;
    lifecycle_state?: string;
    setup_missing?: string[];
    update_available?: boolean;
    blocked_reason?: string | null;
    template_key?: string | null;
    archived_at?: string | null;
    owner_user_id?: string | null;
  } | null>(null);
  const [flowInstance, setFlowInstance] = useState<ReactFlowInstance<StepNodeType, Edge> | null>(null);
  const [fitNonce, setFitNonce] = useState(0);
  const [aiOpen, setAiOpen] = useState(Boolean(openAi));
  const [showUpdate, setShowUpdate] = useState(false);
  const [lifecycleBusy, setLifecycleBusy] = useState(false);
  const [lifecycleError, setLifecycleError] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [draftIssues, setDraftIssues] = useState<DocumentIssue[]>([]);
  const [invalidFields, setInvalidFields] = useState<Set<string>>(new Set());
  const [name, setName] = useState("");
  const [trigger, setTrigger] = useState("ticket.created");
  const [subject, setSubject] = useState("ticket");
  const [ownerUserId, setOwnerUserId] = useState<string>("");
  const [orgUsers, setOrgUsers] = useState<OrgUserOption[]>([]);
  const [orgRoles, setOrgRoles] = useState<RoleOption[]>([]);
  const [capabilities, setCapabilities] = useState<Record<string, unknown>>({});
  const [manualRunText, setManualRunText] = useState<string | null>(null);
  const [view, setView] = useState<"canvas" | "advanced">("canvas");
  const [libraryOpen, setLibraryOpen] = useState(false);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "saved" | "error">("idle");
  const [saveError, setSaveError] = useState<string | null>(null);
  const [dryRun, setDryRun] = useState<null | { text: string; clean: boolean }>(null);
  const [testSubjectId, setTestSubjectId] = useState("");
  const [revision, setRevision] = useState(0);

  const [nodes, setNodes, onNodesChange] = useNodesState<StepNodeType>([]);
  const [edges, setEdges, onEdgesChange] = useEdgesState<Edge>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const wrapper = useRef<HTMLDivElement | null>(null);
  const past = useRef<Snapshot[]>([]);
  const future = useRef<Snapshot[]>([]);
  const clipboard = useRef<Snapshot | null>(null);
  const loadKeyRef = useRef<string | null>(null);
  const docExtras = useRef<{
    loop_max_depth: number;
    inputs?: unknown[];
    execution_mode?: string;
  }>({ loop_max_depth: 1 });
  const [, forceTick] = useState(0);

  const byId = useMemo(() => {
    const map = new Map<string, RegistryNodeView>();
    for (const n of catalogue?.nodes ?? []) map.set(n.id, n);
    return map;
  }, [catalogue]);

  const palette = useMemo(
    () => (catalogue?.nodes ?? []).filter((n) => n.family !== "trigger"),
    [catalogue],
  );

  // --- history ---------------------------------------------------------------

  const snapshot = useCallback(
    (): Snapshot => ({ nodes: nodes.map((n) => ({ ...n, data: { ...n.data } })), edges: edges.map((e) => ({ ...e })) }),
    [nodes, edges],
  );

  const pushHistory = useCallback(() => {
    past.current = [...past.current.slice(-49), snapshot()];
    future.current = [];
    forceTick((t) => t + 1);
  }, [snapshot]);

  const restore = useCallback(
    (snap: Snapshot) => {
      setNodes(snap.nodes);
      setEdges(snap.edges);
    },
    [setNodes, setEdges],
  );

  const undo = useCallback(() => {
    const prev = past.current.pop();
    if (!prev) return;
    future.current = [...future.current, snapshot()];
    restore(prev);
    forceTick((t) => t + 1);
  }, [restore, snapshot]);

  const redo = useCallback(() => {
    const next = future.current.pop();
    if (!next) return;
    past.current = [...past.current, snapshot()];
    restore(next);
    forceTick((t) => t + 1);
  }, [restore, snapshot]);

  // Keep the graph fitted when the canvas changes width (responsive stacking,
  // sidebar collapse or a resized window) instead of leaving nodes past the
  // right edge at an old zoom/pan.
  useEffect(() => {
    const el = wrapper.current;
    if (!el || !flowInstance) return;
    let frame = 0;
    const run = () => {
      window.cancelAnimationFrame(frame);
      frame = window.requestAnimationFrame(() => {
        void flowInstance.fitView({ padding: fitPadding(), minZoom: 0.2, maxZoom: 1, duration: 0 });
      });
    };
    const observer = new ResizeObserver(run);
    observer.observe(el);
    return () => {
      observer.disconnect();
      window.cancelAnimationFrame(frame);
    };
  }, [flowInstance]);

  // Fit once per applied document, after the browser has painted the nodes so
  // their measured sizes are available to React Flow's fitView.
  useEffect(() => {
    if (!flowInstance || fitNonce === 0) return;
    const timer = window.setTimeout(() => {
      void flowInstance.fitView({ padding: fitPadding(), minZoom: 0.2, maxZoom: 1, duration: 0 });
    }, 60);
    return () => window.clearTimeout(timer);
  }, [fitNonce, flowInstance]);

  // --- load ------------------------------------------------------------------

  // One load per (status, ruleId). The catalogue is fetched once and the
  // document is applied from it — the apply step takes the fetched catalogue
  // directly rather than the memoised one, so setting `catalogue` cannot
  // re-trigger the effect (that churn was an infinite fetch loop).
  useEffect(() => {
    if (status !== "authed") return;
    const key = ruleId ?? "__first__";
    if (loadKeyRef.current === key) return;
    loadKeyRef.current = key;
    let cancelled = false;
    let settled = false;

    const apply = async (
      doc: WorkflowDocumentDoc,
      nextMeta: typeof meta,
      initialIssues: DocumentIssue[],
      cat: NodeCatalogueView,
    ) => {
      const localById = new Map<string, RegistryNodeView>();
      for (const n of cat.nodes) localById.set(n.id, n);
      const positions = await layoutDocument(doc, layoutDirection());
      const issuesByNode = new Map<string, string[]>();
      for (const issue of initialIssues) {
        if (!issue.nodeId) continue;
        issuesByNode.set(issue.nodeId, [...(issuesByNode.get(issue.nodeId) ?? []), issue.message]);
      }
      if (cancelled) return;
      docExtras.current = {
        loop_max_depth: doc.loop_max_depth,
        ...(doc.inputs !== undefined ? { inputs: doc.inputs } : {}),
        ...(doc.execution_mode !== undefined ? { execution_mode: doc.execution_mode } : {}),
      };
      const flow = docToFlow(doc, localById, positionsLookup(positions), issuesByNode);
      setNodes(flow.nodes);
      setEdges(flow.edges);
      setFitNonce((n) => n + 1);
      past.current = [];
      future.current = [];
      setMeta(nextMeta);
      setDraftIssues(initialIssues);
    };

    (async () => {
      setLoading(true);
      try {
        const cat = await fetchCatalogue();
        if (cancelled) return;
        setCatalogue(cat);
        const [docs, usersResult, rolesResult, capsResult] = await Promise.all([
          listWorkflowDocuments(),
          listOrgUsers().catch(() => [] as OrgUserOption[]),
          listWorkflowRoles().catch(() => [] as RoleOption[]),
          getWorkflowCapabilities().catch(() => ({} as Record<string, unknown>)),
        ]);
        if (cancelled) return;
        setDocuments(docs);
        setOrgUsers(usersResult);
        setOrgRoles(rolesResult);
        setCapabilities(capsResult);

        if (ruleId) {
          const existingDoc = docs.find((d) => d.id === ruleId);
          if (existingDoc) {
            setName(existingDoc.name);
            setTrigger(existingDoc.trigger_event);
            setSubject(existingDoc.subject_kind || "ticket");
            setOwnerUserId(existingDoc.owner_user_id ?? "");
            await apply(
              parseDocument(existingDoc.definition) ?? emptyDocument(),
              {
                id: existingDoc.id,
                name: existingDoc.name,
                trigger: existingDoc.trigger_event,
                revision: existingDoc.revision,
                lifecycle_state: existingDoc.lifecycle_state,
                setup_missing: existingDoc.setup_missing,
                update_available: existingDoc.update_available,
                blocked_reason: existingDoc.blocked_reason,
                template_key: existingDoc.template_key,
                archived_at: existingDoc.archived_at,
                owner_user_id: existingDoc.owner_user_id,
              },
              [],
              cat,
            );
          } else {
            // Promote a simple rule: derive a document, keep the rule's fields.
            const { data } = await api.api.GET("/api/v1/automation-rules");
            const rules = (data as unknown as SimpleRule[] | undefined) ?? [];
            const rule = rules.find((r) => (r as unknown as { id?: string }).id === ruleId);
            if (rule) {
              const derived = deriveDocumentFromRule(rule);
              setName(`Canvas — ${describeRule(rule).slice(0, 40)}`);
              setTrigger(rule.trigger_event);
              setSubject(rule.subject_kind || "ticket");
              await apply(derived.document, null, derived.issues, cat);
            } else {
              await apply(emptyDocument(), null, [], cat);
            }
          }
        } else if (docs.length > 0 && docs[0]) {
          const first = docs[0];
          setName(first.name);
          setTrigger(first.trigger_event);
          setSubject(first.subject_kind || "ticket");
          setOwnerUserId(first.owner_user_id ?? "");
          await apply(
            parseDocument(first.definition) ?? emptyDocument(),
            {
              id: first.id,
              name: first.name,
              trigger: first.trigger_event,
              revision: first.revision,
              lifecycle_state: first.lifecycle_state,
              setup_missing: first.setup_missing,
              update_available: first.update_available,
              blocked_reason: first.blocked_reason,
              template_key: first.template_key,
              archived_at: first.archived_at,
              owner_user_id: first.owner_user_id,
            },
            [],
            cat,
          );
        } else {
          await apply(emptyDocument(), null, [], cat);
        }
        setRevision((r) => r + 1);
      } catch (e) {
        if (!cancelled) setLoadError(e instanceof Error ? e.message : "Could not open the canvas.");
      } finally {
        if (!cancelled) {
          settled = true;
          setLoading(false);
          setSaveState("idle");
        }
      }
    })();

    return () => {
      cancelled = true;
      // A remount before the load settled (dev StrictMode) must be allowed to
      // retry; a settled load keeps its guard so it never re-fetches.
      if (!settled) loadKeyRef.current = null;
    };
  }, [status, ruleId, setNodes, setEdges]);

  // --- validation ------------------------------------------------------------

  const currentDoc = useCallback(
    () =>
      flowToDoc(nodes, edges, docExtras.current.loop_max_depth, {
        ...(docExtras.current.inputs !== undefined ? { inputs: docExtras.current.inputs } : {}),
        ...(docExtras.current.execution_mode !== undefined
          ? { execution_mode: docExtras.current.execution_mode }
          : {}),
      }),
    [nodes, edges],
  );

  useEffect(() => {
    setInvalidFields(new Set());
  }, [selected]);

  const currentDocJson = useMemo(() => JSON.stringify(currentDoc()), [currentDoc]);
  const savedView = meta?.id ? documents.find((d) => d.id === meta.id) : undefined;
  // Unsaved definition/selector edits block enable/run until Save or Discard.
  const dirty =
    Boolean(meta?.id) &&
    (!savedView ||
      JSON.stringify(parseDocument(savedView.definition) ?? emptyDocument()) !== currentDocJson ||
      savedView.name !== name ||
      savedView.trigger_event !== trigger ||
      (savedView.subject_kind || "ticket") !== subject);

  const issues = useMemo<DocumentIssue[]>(() => {
    const doc = currentDoc();
    const known = new Set(palette.map((n) => n.id));
    const base = [...draftIssues, ...validateDocument(doc, { knownNodeTypes: known })];
    // Per-node param validation against the registry schema, so a missing
    // required field is a badge on the card, not a save-time surprise.
    for (const n of nodes) {
      const reg = byId.get(n.data.nodeType);
      if (!reg) continue;
      const violations = validateAgainstSchema(reg.input_schema as JsonSchema, n.data.params);
      for (const v of violations) {
        base.push({
          nodeId: n.id,
          message: `${v.path || "params"} ${v.message}`,
          severity: "error",
        });
      }
    }
    return base;
  }, [nodes, edges, draftIssues, palette, byId]);

  const issuesByNode = useMemo(() => {
    const map = new Map<string, string[]>();
    for (const issue of issues) {
      if (!issue.nodeId) continue;
      map.set(issue.nodeId, [...(map.get(issue.nodeId) ?? []), issue.message]);
    }
    return map;
  }, [issues]);

  // Reflect validation onto the cards without a re-layout. Returns the SAME
  // array when nothing changed, so the effect that recomputes `issues` from
  // `nodes` cannot ping-pong with this one (React error 185).
  useEffect(() => {
    setNodes((current) => {
      let changed = false;
      const next = current.map((n) => {
        const invalid = (issuesByNode.get(n.id)?.length ?? 0) > 0;
        if (n.data.invalid === invalid) return n;
        changed = true;
        return { ...n, data: { ...n.data, invalid } };
      });
      return changed ? next : current;
    });
  }, [issuesByNode, setNodes]);

  const errorCount = issues.filter((i) => i.severity === "error").length;

  // --- mutation helpers ------------------------------------------------------

  const onConnect = useCallback(
    (connection: Connection) => {
      pushHistory();
      setEdges((eds) => addEdge({ ...connection, markerEnd: { type: MarkerType.ArrowClosed } }, eds));
    },
    [pushHistory, setEdges],
  );

  const makeFlowNode = useCallback(
    (id: string, reg: RegistryNodeView, params: Record<string, unknown>, position: { x: number; y: number }): StepNodeType => ({
      id,
      type: "step",
      position,
      data: {
        nodeType: reg.id,
        params,
        label: reg.label,
        family: reg.family,
        idempotent: reg.idempotent,
        invalid: false,
      },
    }),
    [],
  );

  const addStep = useCallback(
    (reg: RegistryNodeView, position?: { x: number; y: number }) => {
      if (reg.executable === false) return;
      pushHistory();
      const id = `${reg.id.replace(/\./g, "_")}_${Math.random().toString(36).slice(2, 6)}`;
      const params = seedParams(reg.input_schema as JsonSchema);
      const pos = position ?? { x: 80 + nodes.length * 24, y: 120 + nodes.length * 40 };
      setNodes((current) => [...current, makeFlowNode(id, reg, params, pos)]);
      if (selected) {
        setEdges((current) => [
          ...current,
          {
            id: edgeKey(selected, id),
            source: selected,
            target: id,
            markerEnd: { type: MarkerType.ArrowClosed },
          },
        ]);
      }
      setSelected(id);
      setLibraryOpen(false);
    },
    [pushHistory, nodes.length, selected, setNodes, setEdges, makeFlowNode],
  );

  const addBlock = useCallback(
    (block: WorkflowBlock, position?: { x: number; y: number }) => {
      const existing = new Set(nodes.map((n) => n.id));
      const materialized = materializeBlock(block, existing);
      const base = position ?? { x: 100 + nodes.length * 24, y: 140 + nodes.length * 30 };
      const newNodes: StepNodeType[] = [];
      const missing: string[] = [];
      materialized.nodes.forEach((n, idx) => {
        const reg = byId.get(n.node_type);
        if (!reg || reg.executable === false) {
          missing.push(n.node_type);
          return;
        }
        newNodes.push(
          makeFlowNode(n.id, reg, n.params, { x: base.x + (idx % 3) * 310, y: base.y + Math.floor(idx / 3) * 150 }),
        );
      });
      if (missing.length > 0 || newNodes.length !== materialized.nodes.length) {
        setLifecycleError(
          `This template node needs steps that are unavailable in this organisation: ${missing.join(", ")}.`,
        );
        return;
      }
      pushHistory();
      const kept = new Set(newNodes.map((n) => n.id));
      const entryId = kept.has(materialized.entryId) ? materialized.entryId : null;
      const exitId = kept.has(materialized.exitId) ? materialized.exitId : null;
      setNodes((current) => [...current, ...newNodes]);
      setEdges((current) => {
        const internal = materialized.edges
          .filter((e) => kept.has(e.from) && kept.has(e.to))
          .map((e) => ({
            id: edgeKey(e.from, e.to, e.label ?? null),
            source: e.from,
            target: e.to,
            label: e.label,
            markerEnd: { type: MarkerType.ArrowClosed },
          }));
        const link = selected && entryId && entryId !== selected
          ? [{
              id: edgeKey(selected, entryId),
              source: selected,
              target: entryId,
              markerEnd: { type: MarkerType.ArrowClosed },
            }]
          : [];
        return [...current, ...internal, ...link];
      });
      setSelected(exitId ?? newNodes[newNodes.length - 1]?.id ?? null);
      setLibraryOpen(false);
    },
    [pushHistory, nodes, byId, makeFlowNode, selected, setNodes, setEdges],
  );

  const dropPosition = useCallback(
    (event: React.DragEvent): { x: number; y: number } => {
      if (flowInstance) {
        return flowInstance.screenToFlowPosition({ x: event.clientX, y: event.clientY });
      }
      const rect = wrapper.current?.getBoundingClientRect();
      return { x: event.clientX - (rect?.left ?? 0), y: event.clientY - (rect?.top ?? 0) };
    },
    [flowInstance],
  );

  const handleDrop = useCallback(
    (event: React.DragEvent) => {
      const blockId = event.dataTransfer.getData("application/x-marula-block");
      const nodeId = event.dataTransfer.getData("application/x-marula-node");
      if (!blockId && !nodeId) return;
      event.preventDefault();
      const pos = dropPosition(event);
      if (blockId) {
        const block = WORKFLOW_BLOCKS.find((b) => b.id === blockId);
        if (block) addBlock(block, pos);
        return;
      }
      const reg = byId.get(nodeId);
      if (reg) addStep(reg, pos);
    },
    [addBlock, addStep, byId, dropPosition],
  );

  const applyDocumentToFlow = useCallback(
    async (doc: WorkflowDocumentDoc) => {
      const positions = await layoutDocument(doc, layoutDirection());
      const flow = docToFlow(doc, byId, positionsLookup(positions), new Map());
      docExtras.current = {
        loop_max_depth: doc.loop_max_depth,
        ...(doc.inputs !== undefined ? { inputs: doc.inputs } : {}),
        ...(doc.execution_mode !== undefined ? { execution_mode: doc.execution_mode } : {}),
      };
      setNodes(flow.nodes);
      setEdges(flow.edges);
      setDraftIssues([]);
      setInvalidFields(new Set());
      setSelected((current) => (doc.nodes.some((n) => n.id === current) ? current : null));
      setDryRun(null);
      past.current = [];
      future.current = [];
    },
    [byId, setNodes, setEdges],
  );

  const applySavedMeta = useCallback((saved: WorkflowDocumentView) => {
    setName(saved.name);
    setTrigger(saved.trigger_event);
    setSubject(saved.subject_kind || "ticket");
    setOwnerUserId(saved.owner_user_id ?? "");
    setRevision(saved.revision);
    setMeta({
      id: saved.id,
      name: saved.name,
      trigger: saved.trigger_event,
      revision: saved.revision,
      lifecycle_state: saved.lifecycle_state,
      setup_missing: saved.setup_missing,
      update_available: saved.update_available,
      blocked_reason: saved.blocked_reason,
      template_key: saved.template_key,
      archived_at: saved.archived_at,
      owner_user_id: saved.owner_user_id,
    });
    setDocuments((current) => {
      const rest = current.filter((d) => d.id !== saved.id);
      return [...rest, saved];
    });
  }, []);

  // Lifecycle-only responses (enable/pause/owner/archive) must not overwrite
  // selectors the person edited on the canvas before saving.
  const applyLifecycleMeta = useCallback((saved: WorkflowDocumentView) => {
    setOwnerUserId(saved.owner_user_id ?? "");
    setRevision(saved.revision);
    setMeta((current) => ({
      ...(current ?? {
        id: saved.id,
        name: saved.name,
        trigger: saved.trigger_event,
        revision: saved.revision,
      }),
      id: saved.id,
      revision: saved.revision,
      lifecycle_state: saved.lifecycle_state,
      setup_missing: saved.setup_missing,
      update_available: saved.update_available,
      blocked_reason: saved.blocked_reason,
      template_key: saved.template_key,
      archived_at: saved.archived_at,
      owner_user_id: saved.owner_user_id,
    }));
    setDocuments((current) => {
      const rest = current.filter((d) => d.id !== saved.id);
      return [...rest, saved];
    });
  }, []);

  const applySavedView = useCallback(
    async (saved: WorkflowDocumentView) => {
      const previousId = meta?.id;
      const previousSubject = subject;
      applySavedMeta(saved);
      if (saved.id !== previousId || (saved.subject_kind || "ticket") !== previousSubject) {
        setTestSubjectId("");
        setDryRun(null);
        setManualRunText(null);
      }
      const doc = parseDocument(saved.definition) ?? emptyDocument();
      await applyDocumentToFlow(doc);
    },
    [applySavedMeta, applyDocumentToFlow, meta?.id, subject],
  );

  const runLifecycle = useCallback(
    async (action: () => Promise<WorkflowDocumentView>) => {
      setLifecycleBusy(true);
      setLifecycleError(null);
      try {
        const previousId = meta?.id;
        const previousRevision = meta?.revision;
        const saved = await action();
        const documentChanged =
          saved.id !== previousId || saved.revision !== previousRevision;
        if (documentChanged) {
          await applySavedView(saved);
          setSaveState("saved");
        } else {
          // Metadata-only mutations keep unsaved canvas edits, selectors and selection.
          applyLifecycleMeta(saved);
        }
        setShowUpdate(false);
      } catch (e) {
        setLifecycleError(e instanceof Error ? e.message : "The workflow action failed.");
      } finally {
        setLifecycleBusy(false);
      }
    },
    [applyLifecycleMeta, applySavedView, meta?.id, meta?.revision],
  );

  const setEnabled = useCallback(
    async (enabled: boolean) => {
      if (!meta?.id) return;
      if (enabled && dirty) {
        setLifecycleError("Save or discard your changes before enabling this workflow.");
        return;
      }
      await runLifecycle(() => updateWorkflowDocument(meta.id!, { enabled }));
    },
    [dirty, meta, runLifecycle],
  );

  const transferOwner = useCallback(
    async (nextOwner: string) => {
      if (!meta?.id || !nextOwner) return;
      await runLifecycle(() => updateWorkflowDocument(meta.id!, { owner_user_id: nextOwner }));
    },
    [meta, runLifecycle],
  );

  const runManual = useCallback(async () => {
    if (!meta?.id) return;
    if (dirty) {
      setLifecycleError("Save or discard your changes before running this workflow.");
      return;
    }
    setLifecycleError(null);
    setManualRunText(null);
    if (subject !== "organization" && testSubjectId.trim() === "") {
      setLifecycleError(
        "Enter a test record id for this subject kind before starting a manual run.",
      );
      return;
    }
    setLifecycleBusy(true);
    try {
      const result = await runWorkflowDocument(meta.id, {
        subject_kind: subject,
        ...(subject !== "organization" && testSubjectId.trim() !== ""
          ? { subject_id: testSubjectId.trim() }
          : {}),
      });
      setManualRunText(`Manual run started (${result.status}). The run executes as the workflow owner.`);
    } catch (e) {
      setLifecycleError(e instanceof Error ? e.message : "Could not start a manual run.");
    } finally {
      setLifecycleBusy(false);
    }
  }, [dirty, meta, subject, testSubjectId]);

  const acceptAiDraft = useCallback(
    async (draft: AuthorDraft, mode: "new" | "refine") => {
      if (!draft.draft) return;
      const doc = parseDocument(draft.draft);
      if (!doc) {
        setLifecycleError("The AI draft did not contain a readable workflow document.");
        return;
      }
      if (draft.name) setName(draft.name);
      if (draft.trigger_event) setTrigger(draft.trigger_event);
      if (mode === "new") {
        // A new AI workflow must create a separate record on Save, not update
        // whichever workflow happened to be open on the canvas.
        setMeta((current) => ({
          ...(current ?? { name: draft.name ?? "", trigger: draft.trigger_event ?? trigger, revision: 0 }),
          id: undefined,
          name: draft.name ?? name,
          trigger: draft.trigger_event ?? trigger,
          revision: 0,
          lifecycle_state: undefined,
          setup_missing: [],
          update_available: false,
          blocked_reason: null,
          template_key: null,
          archived_at: null,
          owner_user_id: null,
        }));
        setOwnerUserId("");
        setRevision(0);
      }
      await applyDocumentToFlow(doc);
      setAiOpen(false);
      setView("canvas");
      setSaveState("idle");
    },
    [applyDocumentToFlow, name, subject, trigger],
  );

  const acceptAdvancedDocument = useCallback(
    async (doc: WorkflowDocumentDoc) => {
      await applyDocumentToFlow(doc);
      setView("canvas");
    },
    [applyDocumentToFlow],
  );

  const updateParams = useCallback(
    (nodeId: string, key: string, value: unknown) => {
      pushHistory();
      setNodes((current) =>
        current.map((n) =>
          n.id === nodeId ? { ...n, data: { ...n.data, params: { ...n.data.params, [key]: value } } } : n,
        ),
      );
    },
    [pushHistory, setNodes],
  );

  const removeNode = useCallback(
    (nodeId: string) => {
      pushHistory();
      setNodes((current) => current.filter((n) => n.id !== nodeId));
      setEdges((current) => current.filter((e) => e.source !== nodeId && e.target !== nodeId));
      setSelected((s) => (s === nodeId ? null : s));
    },
    [pushHistory, setNodes, setEdges],
  );

  const connectTo = useCallback(
    (from: string, to: string) => {
      if (from === to) return;
      pushHistory();
      setEdges((current) =>
        addEdge(
          { id: edgeKey(from, to), source: from, target: to, markerEnd: { type: MarkerType.ArrowClosed } },
          current,
        ),
      );
    },
    [pushHistory, setEdges],
  );

  const autoLayout = useCallback(async () => {
    pushHistory();
    const doc = currentDoc();
    const positions = await layoutDocument(doc, layoutDirection());
    const positionOf = positionsLookup(positions);
    setNodes((current) => current.map((n) => ({ ...n, position: positionOf(n.id) })));
  }, [currentDoc, pushHistory, setNodes]);

  const copySelection = useCallback(() => {
    const sel = nodes.filter((n) => n.selected);
    if (sel.length === 0) return;
    const ids = new Set(sel.map((n) => n.id));
    clipboard.current = {
      nodes: sel.map((n) => ({ ...n, data: { ...n.data } })),
      edges: edges.filter((e) => ids.has(e.source) && ids.has(e.target)).map((e) => ({ ...e })),
    };
  }, [nodes, edges]);

  const paste = useCallback(() => {
    const clip = clipboard.current;
    if (!clip || clip.nodes.length === 0) return;
    pushHistory();
    const remap = new Map<string, string>();
    const fresh = clip.nodes.map((n) => {
      const id = `${n.id}_copy${Math.random().toString(36).slice(2, 5)}`;
      remap.set(n.id, id);
      return { ...n, id, selected: true, position: { x: n.position.x + 40, y: n.position.y + 40 } };
    });
    setNodes((current) => [...current.map((n) => ({ ...n, selected: false })), ...fresh]);
    setEdges((current) => [
      ...current,
      ...clip.edges.map((e) => ({
        ...e,
        id: edgeKey(remap.get(e.source) ?? e.source, remap.get(e.target) ?? e.target, typeof e.label === "string" ? e.label : null),
        source: remap.get(e.source) ?? e.source,
        target: remap.get(e.target) ?? e.target,
      })),
    ]);
  }, [pushHistory, setNodes, setEdges]);

  const onKeyDown = useCallback(
    (event: React.KeyboardEvent) => {
      const mod = event.metaKey || event.ctrlKey;
      if (mod && event.key.toLowerCase() === "z" && !event.shiftKey) {
        event.preventDefault();
        undo();
      } else if ((mod && event.key.toLowerCase() === "y") || (mod && event.shiftKey && event.key.toLowerCase() === "z")) {
        event.preventDefault();
        redo();
      } else if (mod && event.key.toLowerCase() === "c") {
        copySelection();
      } else if (mod && event.key.toLowerCase() === "v") {
        paste();
      }
    },
    [undo, redo, copySelection, paste],
  );

  // --- save ------------------------------------------------------------------

  const discardChanges = useCallback(async () => {
    if (!meta?.id) return;
    setLifecycleBusy(true);
    setLifecycleError(null);
    try {
      const saved = await getWorkflowDocument(meta.id);
      await applySavedView(saved);
      setSaveState("idle");
    } catch (e) {
      setLifecycleError(e instanceof Error ? e.message : "Could not reload the saved workflow.");
    } finally {
      setLifecycleBusy(false);
    }
  }, [applySavedView, meta?.id]);

  const save = useCallback(async () => {
    if (invalidFields.size > 0) {
      setSaveState("error");
      setSaveError("Fix invalid JSON fields before saving.");
      return;
    }
    if (
      meta?.id &&
      meta.lifecycle_state === "active" &&
      typeof window !== "undefined" &&
      !window.confirm("This workflow is active. Save this revision and update the running version?")
    ) {
      return;
    }
    setSaveState("saving");
    setSaveError(null);
    const definition = currentDoc();
    try {
      const saved = meta?.id
        ? await updateWorkflowDocument(meta.id, {
            name,
            trigger_event: trigger,
            subject_kind: subject,
            definition,
            expected_revision: meta.revision,
          })
        : await createWorkflowDocument({
            name,
            trigger_event: trigger,
            subject_kind: subject,
            definition,
          });
      setMeta({
        id: saved.id,
        name: saved.name,
        trigger: saved.trigger_event,
        revision: saved.revision,
        lifecycle_state: saved.lifecycle_state,
        setup_missing: saved.setup_missing,
        update_available: saved.update_available,
        blocked_reason: saved.blocked_reason,
        template_key: saved.template_key,
        archived_at: saved.archived_at,
        owner_user_id: saved.owner_user_id,
      });
      setOwnerUserId(saved.owner_user_id ?? ownerUserId);
      setSaveState("saved");
      setDocuments((current) => {
        const rest = current.filter((d) => d.id !== saved.id);
        return [...rest, saved];
      });
    } catch (e) {
      setSaveState("error");
      setSaveError(e instanceof Error ? e.message : "Could not save.");
    }
  }, [currentDoc, invalidFields, meta, name, trigger, subject, ownerUserId]);

  const runPreflight = useCallback(async () => {
    if (invalidFields.size > 0) {
      setDryRun({ text: "Fix invalid JSON fields before running a simulation.", clean: false });
      return;
    }
    if (dirty) {
      setDryRun({
        text: "Save or discard your changes first — Test run simulates the saved workflow.",
        clean: false,
      });
      return;
    }
    if (errorCount > 0) {
      setDryRun({ text: `${errorCount} problem${errorCount === 1 ? "" : "s"} to fix before this can run.`, clean: false });
      return;
    }
    if (!meta?.id) {
      setDryRun({
        text: "Save first — then Test run executes a side-effect-free simulation with the engine's own validator.",
        clean: true,
      });
      return;
    }
    if (subject !== "organization" && testSubjectId.trim() === "") {
      setDryRun({
        text: "Enter a test record id for this subject kind, then Test run previews the workflow without side effects.",
        clean: false,
      });
      return;
    }
    try {
      const result = await simulateWorkflow(meta.id, {
        subject_kind: subject,
        ...(subject !== "organization" && testSubjectId.trim() !== ""
          ? { subject_id: testSubjectId.trim() }
          : {}),
      });
      const warnings = result.warnings.length > 0 ? ` Warnings: ${result.warnings.join("; ")}` : "";
      setDryRun({
        text: `Simulation only: ${result.steps.length} step${result.steps.length === 1 ? "" : "s"}, ${result.effects.length} effect${result.effects.length === 1 ? "" : "s"}, ${result.human_tasks.length} human task${result.human_tasks.length === 1 ? "" : "s"}, ${result.ai_steps.length} AI step${result.ai_steps.length === 1 ? "" : "s"}. Nothing was sent or changed.${warnings}`,
        clean: result.warnings.length === 0,
      });
    } catch (e) {
      setDryRun({
        text:
          e instanceof Error
            ? `${e.message} (Simulation validates and previews without side effects.)`
            : "Simulation failed.",
        clean: false,
      });
    }
  }, [dirty, errorCount, invalidFields, meta, subject, testSubjectId]);

  if (status === "loading" || loading) {
    return (
      <div className="wf" aria-busy="true">
        <div className="wf-center">
          <Spinner />
        </div>
      </div>
    );
  }

  if (loadError) {
    return (
      <div className="wf">
        <EmptyState
          message={`The canvas could not open. ${loadError}`}
          action={<Button onClick={() => window.location.reload()}>Retry</Button>}
        />
      </div>
    );
  }

  const selectedNode = nodes.find((n) => n.id === selected) ?? null;

  return (
    <div className="wf" data-testid="workflow-canvas-root" style={{ position: "relative" }}>
      <a href="#wf-inspector" className="wf-skip">
        Skip to the step settings
      </a>
      <header className="wf-h">
        <div className="wf-title-bar">
          <div className="wf-head">
            <div className="wf-crumb">
              <Link href="/automations">Workflows</Link> ›{" "}
              <Link href="/automations/templates">Templates</Link> ›{" "}
              <Link href="/automations/runs">Runs</Link> ›{" "}
              <Link href="/automations/tasks">My tasks</Link>
            </div>
            <div className="wf-title-row">
              <h1>{name || "Untitled workflow"}</h1>
              <Badge tone={meta?.id ? "neutral" : "warning"}>{meta?.id ? `v${revision}` : "Draft"}</Badge>
              {meta?.lifecycle_state ? <Badge tone="neutral">{meta.lifecycle_state.replace(/_/g, " ")}</Badge> : null}
              {meta?.template_key ? <Badge tone="neutral">{meta.template_key}</Badge> : null}
            </div>
          </div>
          <div className="wf-actions">
            <div role="group" aria-label="View" className="wf-viewswitch">
              <Button
                variant={view === "canvas" ? "primary" : "ghost"}
                size="sm"
                data-testid="workflow-view-canvas"
                onClick={() => setView("canvas")}
              >
                Canvas
              </Button>
              <Button
                variant={view === "advanced" ? "primary" : "ghost"}
                size="sm"
                data-testid="workflow-view-advanced"
                onClick={() => setView("advanced")}
              >
                Advanced
              </Button>
            </div>
            <Button variant="primary" size="sm" data-testid="workflow-build-ai" onClick={() => setAiOpen(true)}>
              Build with AI
            </Button>
            {meta?.id ? (
              <Button
                variant="ghost"
                size="sm"
                data-testid="workflow-fork"
                disabled={lifecycleBusy || dirty}
                title={dirty ? "Save or discard your changes before forking" : undefined}
                onClick={() => runLifecycle(() => forkWorkflow(meta.id!))}
              >
                Fork
              </Button>
            ) : null}
            {meta?.id && (meta.archived_at ? (
              <Button variant="secondary" size="sm" disabled={lifecycleBusy} onClick={() => runLifecycle(() => restoreWorkflow(meta.id!))}>
                Restore
              </Button>
            ) : (
              <>
                {meta.lifecycle_state === "active" ? (
                  <Button
                    variant="ghost"
                    size="sm"
                    data-testid="workflow-pause"
                    disabled={lifecycleBusy}
                    onClick={() => void setEnabled(false)}
                  >
                    Pause
                  </Button>
                ) : (
                  <Button
                    variant="secondary"
                    size="sm"
                    data-testid="workflow-enable"
                    disabled={lifecycleBusy}
                    onClick={() => void setEnabled(true)}
                  >
                    Enable
                  </Button>
                )}
                <Button
                  variant="ghost"
                  size="sm"
                  data-testid="workflow-archive"
                  disabled={lifecycleBusy}
                  onClick={() => runLifecycle(() => archiveWorkflow(meta.id!))}
                >
                  Archive
                </Button>
              </>
            ))}
            {meta?.id && !meta.archived_at && trigger === "trigger.manual" ? (
              <Button
                variant="secondary"
                size="sm"
                data-testid="workflow-run-now"
                disabled={lifecycleBusy || dirty}
                title={dirty ? "Save or discard your changes before running" : undefined}
                onClick={() => void runManual()}
              >
                Run now
              </Button>
            ) : null}
            <Button
              variant="secondary"
              size="sm"
              data-testid="workflow-test-run"
              disabled={dirty}
              title={dirty ? "Save or discard your changes before testing" : undefined}
              onClick={runPreflight}
            >
              Test run
            </Button>
            <Button
              variant="primary"
              size="sm"
              data-testid="workflow-save"
              onClick={save}
              disabled={saveState === "saving" || invalidFields.size > 0}
              title={invalidFields.size > 0 ? "Fix invalid JSON fields before saving" : undefined}
            >
              {meta?.id ? "Save" : "Create workflow"}
            </Button>
          </div>
        </div>
        <div className="wf-selectors">
          <label className="wf-subject">
            <span>When</span>
            <select
              aria-label="What starts this workflow"
              value={trigger}
              onChange={(e) => setTrigger(e.target.value)}
            >
              {!TRIGGER_OPTIONS.some((o) => o.id === trigger) ? (
                <option value={trigger}>{trigger}</option>
              ) : null}
              {TRIGGER_OPTIONS.map((o) => (
                <option key={o.id} value={o.id}>
                  {o.label}
                </option>
              ))}
            </select>
          </label>
          <label className="wf-subject">
            <span>Applies to</span>
            <select
              aria-label="What this workflow runs against"
              value={subject}
              onChange={(e) => {
                const next = e.target.value;
                setSubject(next);
                setTestSubjectId("");
                setDryRun(null);
                setManualRunText(null);
              }}
            >
              {!SUBJECT_OPTIONS.some((o) => o.id === subject) ? (
                <option value={subject}>{subject}</option>
              ) : null}
              {SUBJECT_OPTIONS.map((o) => (
                <option key={o.id} value={o.id}>
                  {o.label}
                </option>
              ))}
            </select>
          </label>
          {meta?.id && orgUsers.length > 0 ? (
            <label className="wf-subject">
              <span>Owner</span>
              <select
                aria-label="Workflow owner (runs as this person)"
                value={ownerUserId}
                disabled={lifecycleBusy}
                onChange={(e) => {
                  const next = e.target.value;
                  if (next) void transferOwner(next);
                }}
              >
                {!orgUsers.some((u) => u.id === ownerUserId) ? (
                  <option value={ownerUserId}>{ownerUserId ? "Current owner (unavailable)" : "Choose an owner"}</option>
                ) : null}
                {orgUsers
                  .filter((u) => u.is_active)
                  .map((u) => (
                    <option key={u.id} value={u.id}>
                      {u.display_name} ({u.email})
                    </option>
                  ))}
              </select>
            </label>
          ) : null}
          {dirty ? (
            <Button
              variant="ghost"
              size="sm"
              data-testid="workflow-discard"
              disabled={lifecycleBusy}
              onClick={() => void discardChanges()}
              title="Reload the saved workflow and drop unsaved edits"
            >
              Discard changes
            </Button>
          ) : null}
          <span className="wf-saved">
            {dirty
              ? "Unsaved changes"
              : saveState === "saving"
                ? "Saving…"
                : saveState === "saved"
                  ? "Saved just now"
                  : saveState === "error"
                    ? (saveError ?? "Not saved")
                    : meta?.id
                      ? `Saved · v${revision}`
                      : "Not saved yet"}
          </span>
        </div>
      </header>

      {lifecycleError ? (
        <div role="alert" className="wf-strip" style={{ color: "var(--m-danger)", padding: "6px 20px" }}>
          {lifecycleError}
        </div>
      ) : null}
      {manualRunText ? (
        <div
          role="status"
          data-testid="workflow-manual-run-status"
          style={{ padding: "8px 20px", background: "var(--m-surface-2)", borderBottom: "1px solid var(--m-border)", fontSize: 13 }}
        >
          {manualRunText}
        </div>
      ) : null}
      {meta && ((meta.setup_missing && meta.setup_missing.length > 0) || (meta.lifecycle_state === "paused" && meta.template_key)) ? (
        <div
          role="status"
          style={{
            display: "flex",
            alignItems: "center",
            gap: 10,
            padding: "8px 20px",
            background: "var(--m-surface-2)",
            borderBottom: "1px solid var(--m-border)",
            fontSize: 13,
            flexWrap: "wrap",
          }}
        >
          <span>
            {meta.setup_missing && meta.setup_missing.length > 0 ? (
              <>
                Needs setup before enabling: <strong>{meta.setup_missing.join(", ")}</strong>
              </>
            ) : (
              <>This template started paused. Review the steps and confirm setup before it runs.</>
            )}
          </span>
          <Button
            variant="primary"
            size="sm"
            data-testid="workflow-confirm-setup"
            disabled={lifecycleBusy || dirty}
            title={dirty ? "Save or discard your changes before enabling" : undefined}
            onClick={() => meta.id && runLifecycle(() => confirmWorkflowSetup(meta.id!, true))}
          >
            Confirm setup &amp; enable
          </Button>
          <Link href="/settings/ai" className="wf-hint">Open Settings → AI</Link>
        </div>
      ) : null}
      {meta?.blocked_reason ? (
        <div role="alert" style={{ padding: "8px 20px", background: "var(--m-surface-2)", borderBottom: "1px solid var(--m-border)", fontSize: 13 }}>
          Blocked: {meta.blocked_reason}. Choose an active owner with the required permissions above to resolve.
        </div>
      ) : null}
      {meta?.update_available && meta.id ? (
        <div role="status" style={{ display: "flex", alignItems: "center", gap: 10, padding: "8px 20px", background: "var(--m-surface-2)", borderBottom: "1px solid var(--m-border)", fontSize: 13 }}>
          <span>A template update is available.</span>
          <Button
            variant="secondary"
            size="sm"
            data-testid="workflow-review-update"
            onClick={() => setShowUpdate(true)}
          >
            Review update
          </Button>
        </div>
      ) : null}

      <div className="wf-stage">
      {showUpdate && meta?.id ? (
        <TemplateUpdatePanel
          workflowId={meta.id}
          onApplied={(saved) => {
            void applySavedView(saved);
            setShowUpdate(false);
          }}
          onDismissed={() => {
            setMeta((m) => (m ? { ...m, update_available: false } : m));
            setShowUpdate(false);
          }}
          onClose={() => setShowUpdate(false)}
        />
      ) : null}

      {view === "advanced" ? (
        <AdvancedView doc={currentDoc()} issues={issues} onApply={acceptAdvancedDocument} registry={byId} />
      ) : (
        <div
          className="wf-body"
          ref={wrapper}
          onKeyDown={onKeyDown}
          onDragOver={(e) => e.preventDefault()}
          onDrop={handleDrop}
          tabIndex={-1}
        >
          <ReactFlowProvider>
            <FitViewOnReady key={fitNonce} />
            <ReactFlow
              nodes={nodes}
              edges={edges}
              nodeTypes={NODE_TYPES}
              onNodesChange={onNodesChange}
              onEdgesChange={onEdgesChange}
              onConnect={onConnect}
              onNodeDragStart={pushHistory}
              onSelectionChange={({ nodes: sel }) => setSelected(sel[0]?.id ?? null)}
              onNodeClick={(_, node) => setSelected(node.id)}
              onInit={(instance) => setFlowInstance(instance)}
              nodesFocusable
              edgesFocusable
              elementsSelectable
              fitView
              minZoom={0.2}
              fitViewOptions={{ padding: fitPadding(), minZoom: 0.2, maxZoom: 1 }}
              proOptions={{ hideAttribution: true }}
              ariaLabelConfig={{
                "node.a11yDescription.default":
                  "Press Enter to select this step. With it selected, arrow keys move it and Delete removes it.",
                "edge.a11yDescription.default": "Press Enter to select this connection.",
                "controls.ariaLabel": "Canvas controls",
              }}
            >
              <Background variant={BackgroundVariant.Dots} gap={22} size={1.3} color="var(--m-border)" />
              <Controls showInteractive={false} aria-label="Canvas controls" />
              <MiniMap
                className="wf-minimap"
                pannable
                zoomable
                bgColor="var(--m-surface)"
                maskColor="var(--m-surface-2)"
                nodeColor="var(--m-input)"
                ariaLabel="Mini map of the workflow"
              />
              <Panel position="top-left" className="wf-tools">
                <Button variant="primary" size="sm" data-testid="workflow-add-step" onClick={() => setLibraryOpen((v) => !v)} aria-expanded={libraryOpen}>
                  Add step
                </Button>
                <Button variant="ghost" size="sm" onClick={undo} disabled={past.current.length === 0} aria-label="Undo">
                  Undo
                </Button>
                <Button variant="ghost" size="sm" onClick={redo} disabled={future.current.length === 0} aria-label="Redo">
                  Redo
                </Button>
                <Button variant="ghost" size="sm" onClick={autoLayout}>
                  Auto layout
                </Button>
              </Panel>
              <Panel position="bottom-center" className="wf-validate-panel">
                <div className={`wf-strip${errorCount === 0 && issues.length === 0 ? " clean" : ""}`} role="status" aria-live="polite">
                  {issues.length === 0 ? (
                    <>This workflow checks out. No embedded code, every field valid.</>
                  ) : (
                    <>
                      <b>{errorCount > 0 ? `${errorCount} problem${errorCount === 1 ? "" : "s"}` : "Checks out"}</b>
                      <span>— {issues[0]?.message}</span>
                    </>
                  )}
                </div>
              </Panel>
            </ReactFlow>
          </ReactFlowProvider>

          {libraryOpen ? (
            <LibraryPanel
              palette={palette}
              blocks={WORKFLOW_BLOCKS}
              capabilities={capabilities}
              onPick={addStep}
              onPickBlock={addBlock}
              onBuildAi={() => {
                setLibraryOpen(false);
                setAiOpen(true);
              }}
              onClose={() => setLibraryOpen(false)}
            />
          ) : null}

          <aside className="wf-insp" id="wf-inspector" aria-label="Step settings">
            {selectedNode ? (
              <Inspector
                node={selectedNode}
                registry={byId.get(selectedNode.data.nodeType)}
                issues={issuesByNode.get(selectedNode.id) ?? []}
                allNodes={nodes}
                edges={edges}
                byId={byId}
                users={orgUsers}
                roles={orgRoles}
                capabilities={capabilities}
                onParam={updateParams}
                onRemove={removeNode}
                onConnect={connectTo}
                onFieldValidity={(key, invalid) =>
                  setInvalidFields((current) => {
                    if (invalid === current.has(key)) return current;
                    const next = new Set(current);
                    if (invalid) next.add(key);
                    else next.delete(key);
                    return next;
                  })
                }
              />
            ) : (
              <div className="wf-insp-b">
                <div className="wf-note">
                  Select a step to edit its settings. Every input here is rendered from the step
                  catalogue&apos;s own schema, so it matches what the engine runs.
                </div>
                {subject !== "organization" ? (
                  <div className="wf-sec">
                    <h4>Test record</h4>
                    <label className="wf-hint" style={{ display: "grid", gap: 4 }}>
                      Record id for Test run and Run now (a real {subject} in this org)
                      <input
                        className="wf-fi"
                        aria-label="Test record id"
                        data-testid="workflow-test-subject"
                        placeholder={`Paste a ${subject} id`}
                        value={testSubjectId}
                        onChange={(e) => setTestSubjectId(e.target.value)}
                      />
                    </label>
                  </div>
                ) : null}
                {dryRun ? (
                  <div className="wf-sec">
                    <h4>Test run</h4>
                    <div className="wf-note" data-testid="workflow-test-result">{dryRun.text}</div>
                  </div>
                ) : null}
              </div>
            )}
          </aside>
        </div>
      )}
      {aiOpen ? (
        <BuildWithAiPanel
          open={aiOpen}
          onClose={() => setAiOpen(false)}
          currentDoc={meta?.id ? currentDoc() : null}
          subjectKind={subject}
          triggerEvent={trigger}
          onAccept={acceptAiDraft}
        />
      ) : null}
      </div>
    </div>
  );
}

// --- library / palette (drag-and-drop nodes + template blocks) --------------

function LibraryPanel({
  palette,
  blocks,
  capabilities,
  onPick,
  onPickBlock,
  onBuildAi,
  onClose,
}: {
  palette: RegistryNodeView[];
  blocks: WorkflowBlock[];
  capabilities: Record<string, unknown>;
  onPick: (reg: RegistryNodeView, position?: { x: number; y: number }) => void;
  onPickBlock: (block: WorkflowBlock, position?: { x: number; y: number }) => void;
  onBuildAi: () => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const libRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  useFocusTrap(libRef, true, onClose, searchRef);
  const q = query.trim().toLowerCase();
  const blocksFiltered = useMemo(
    () =>
      blocks.filter((b) => {
        if (!q) return true;
        const hay = `${b.label} ${b.description} ${b.keywords.join(" ")} ${b.category}`.toLowerCase();
        return q.split(/\s+/).every((word) => hay.includes(word));
      }),
    [blocks, q],
  );
  const groups = useMemo(() => {
    const filtered = palette.filter((n) => {
      if (!q) return true;
      const hay = `${n.label} ${n.id} ${n.help?.summary ?? ""} ${(n.help?.keywords ?? []).join(" ")} ${n.help?.category ?? ""}`.toLowerCase();
      return q.split(/\s+/).every((word) => hay.includes(word));
    });
    const byCategory = new Map<string, RegistryNodeView[]>();
    for (const n of filtered) {
      const cat = n.help?.category ?? n.family;
      byCategory.set(cat, [...(byCategory.get(cat) ?? []), n]);
    }
    return [...byCategory.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  }, [palette, q]);

  return (
    <div ref={libRef} className="wf-lib" role="dialog" aria-modal="true" aria-label="Add a step">
      <div className="wf-lib-h">
        <div className="wf-lib-hrow">
          <b className="wf-lib-title">Add a step</b>
          <span className="wf-sp" />
          <Button variant="primary" size="sm" onClick={onBuildAi}>
            Build with AI
          </Button>
          <Button variant="ghost" size="sm" onClick={onClose} aria-label="Close the step library">
            Close
          </Button>
        </div>
        <input
          ref={searchRef}
          className="wf-fi wf-fi-search"
          placeholder="Search steps, template nodes, people, data…"
          aria-label="Search steps and template nodes"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        <div className="wf-hint" style={{ marginTop: 6 }}>
          Drag a step or template node onto the canvas, or click to add it after the selected step.
        </div>
      </div>
      <div className="wf-lib-b">
        {blocksFiltered.length > 0 ? (
          <div>
            <div className="wf-lib-g">Template nodes</div>
            {blocksFiltered.map((block) => (
              <button
                key={block.id}
                type="button"
                data-testid={`wf-block-${block.id}`}
                className="wf-lib-it"
                draggable
                title={`${block.description} Drag onto the canvas or click to add.`}
                onDragStart={(e) => {
                  e.dataTransfer.setData("application/x-marula-block", block.id);
                  e.dataTransfer.effectAllowed = "copy";
                }}
                onClick={() => onPickBlock(block)}
              >
                <span className="wfnd-i" aria-hidden="true">
                  {block.category.slice(0, 1).toUpperCase()}
                </span>
                <span>
                  <b>{block.label}</b>
                  <span>{block.description}</span>
                </span>
              </button>
            ))}
          </div>
        ) : null}
        {groups.map(([category, items]) => (
          <div key={category}>
            <div className="wf-lib-g">{category}</div>
            {items.map((n) => {
              const runnable = n.executable !== false;
              const setupReady = (n.help?.setup ?? []).every(
                (cap) => capabilities[cap] === true || cap === "portal",
              );
              return (
                <button
                  key={n.id}
                  type="button"
                  data-testid={`wf-node-${n.id}`}
                  className="wf-lib-it"
                  draggable={runnable}
                  disabled={!runnable}
                  aria-disabled={!runnable || undefined}
                  title={
                    !runnable
                      ? "This step is declared but its executor is not available in this build yet."
                      : (n.help?.when_to_use ?? n.agent_description)
                  }
                  onDragStart={(e) => {
                    if (!runnable) {
                      e.preventDefault();
                      return;
                    }
                    e.dataTransfer.setData("application/x-marula-node", n.id);
                    e.dataTransfer.effectAllowed = "copy";
                  }}
                  onClick={() => runnable && onPick(n)}
                >
                  <span className="wfnd-i" aria-hidden="true">
                    {(n.help?.category ?? n.family).slice(0, 1).toUpperCase()}
                  </span>
                  <span>
                    <b>
                      {n.label}
                      {!runnable ? " · unavailable" : !setupReady ? " · needs setup" : ""}
                    </b>
                    <span>{n.help?.summary ?? n.agent_description.slice(0, 80)}</span>
                  </span>
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  );
}

// --- inspector (schema-driven) ----------------------------------------------

function Inspector({
  node,
  registry,
  issues,
  allNodes,
  edges,
  byId,
  users,
  roles,
  capabilities,
  onParam,
  onRemove,
  onConnect,
  onFieldValidity,
}: {
  node: StepNodeType;
  registry: RegistryNodeView | undefined;
  issues: string[];
  allNodes: StepNodeType[];
  edges: Edge[];
  byId: Map<string, RegistryNodeView>;
  users: OrgUserOption[];
  roles: RoleOption[];
  capabilities: Record<string, unknown>;
  onParam: (nodeId: string, key: string, value: unknown) => void;
  onRemove: (nodeId: string) => void;
  onConnect: (from: string, to: string) => void;
  onFieldValidity: (fieldKey: string, invalid: boolean) => void;
}) {
  const fields = useMemo(
    () => schemaFields((registry?.input_schema ?? {}) as JsonSchema),
    [registry],
  );
  const help = registry?.help;
  const helpField = (key: string) => help?.fields.find((f) => f.key === key);
  const templateValue = typeof node.data.params.template === "string" ? node.data.params.template : "";
  const templateFields =
    node.data.params.fields !== null && typeof node.data.params.fields === "object"
      ? (node.data.params.fields as Record<string, unknown>)
      : {};
  const preview = templateValue.replace(/\{([a-zA-Z0-9_.]+)\}/g, (match, name) => {
    const v = templateFields[name];
    if (v !== null && typeof v === "object" && !Array.isArray(v)) {
      const ref = (v as { $ref?: { node?: string; path?: string } }).$ref;
      if (ref?.node && ref.path) return `[${ref.node}.${ref.path}]`;
    }
    return typeof v === "string" || typeof v === "number" || typeof v === "boolean" ? String(v) : match;
  });
  const placeholderNames: string[] = Array.from(
    new Set(
      Array.from(templateValue.matchAll(/\{([a-zA-Z0-9_.]+)\}/g), (m) => m[1]).filter(
        (v): v is string => typeof v === "string",
      ),
    ),
  );
  const insertToken = (token: string) => {
    const nextTemplate = `${templateValue}{${token}}`;
    onParam(node.id, "template", nextTemplate);
    if (!(token in templateFields)) {
      onParam(node.id, "fields", { ...templateFields, [token]: `sample-${token.replace(/\./g, "-")}` });
    }
  };
  const upstreamIds = useMemo(() => {
    const incoming = new Map<string, string[]>();
    for (const edge of edges) {
      const list = incoming.get(edge.target) ?? [];
      list.push(edge.source);
      incoming.set(edge.target, list);
    }
    const seen = new Set<string>();
    const stack = [...(incoming.get(node.id) ?? [])];
    while (stack.length > 0) {
      const id = stack.pop() as string;
      if (seen.has(id) || id === node.id) continue;
      seen.add(id);
      for (const parent of incoming.get(id) ?? []) stack.push(parent);
    }
    return seen;
  }, [edges, node.id]);
  return (
    <>
      <div className="wf-insp-h">
        <div>
          <b>{registry?.label ?? node.id}</b>
          <span className="s">{node.id}</span>
        </div>
      </div>
      <div className="wf-insp-b">
        {help ? (
          <div className="wf-sec">
            <h4>About this step</h4>
            <p className="wf-hint" style={{ margin: "0 0 6px" }} title={help.when_to_use}>
              {help.summary}
            </p>
            {help.when_not_to_use ? (
              <p className="wf-hint" style={{ margin: "0 0 6px" }}>
                Not for: {help.when_not_to_use}
              </p>
            ) : null}
            <div className="wf-hint">{help.repeat_safety}</div>
            {help.output_hint ? <div className="wf-hint">Output: {help.output_hint}</div> : null}
            {help.setup.length > 0 ? (
              <div className="wf-hint">
                Setup:{" "}
                {help.setup.map((cap) => (
                  <span key={cap}>
                    {cap} ({capabilities[cap] === true || cap === "portal" ? "ready" : "needs setup"}){" "}
                  </span>
                ))}
              </div>
            ) : null}
            {help.ai_note ? <div className="wf-hint">{help.ai_note}</div> : null}
            <a
              className="wf-hint"
              href={`/docs/reference/workflow-node-catalogue#${help.docs_anchor}`}
              target="_blank"
              rel="noreferrer"
            >
              Node catalogue help
            </a>
          </div>
        ) : null}
        {issues.length > 0 ? (
          <div className="wf-sec">
            <h4>Needs attention</h4>
            <ul className="wf-hint wf-issues">
              {issues.map((m, i) => (
                <li key={i}>{m}</li>
              ))}
            </ul>
          </div>
        ) : null}

        <div className="wf-sec">
          <h4>Settings</h4>
          {fields.length === 0 ? (
            <div className="wf-hint">This step takes no settings.</div>
          ) : (
            fields.map((field) => {
              const hf = helpField(field.key);
              const grouped = field.key === "userIds" || field.key === "approvers";
              return (
                <div className="wf-f" key={field.key}>
                  <label htmlFor={grouped ? undefined : `wf-f-${field.key}`}>
                    {hf?.label ?? field.label}
                    {field.required ? " *" : ""}
                  </label>
                  <FieldControl
                    field={field}
                    value={node.data.params[field.key]}
                    users={users}
                    roles={roles}
                    onChange={(v) => onParam(node.id, field.key, v)}
                    onValidityChange={(invalid) =>
                      onFieldValidity(`${node.id}:${field.key}`, invalid)
                    }
                  />
                  {hf?.help || field.description ? (
                    <div className="wf-hint">{hf?.help ?? field.description}</div>
                  ) : null}
                  {hf?.placeholder || hf?.example !== undefined ? (
                    <div className="wf-hint">
                      Example: {hf?.placeholder ?? String(hf?.example)}
                    </div>
                  ) : null}
                </div>
              );
            })
          )}
        </div>

        {node.data.nodeType === "value.template" ? (
          <div className="wf-sec">
            <h4>Data tokens</h4>
            <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
              {["client.name", "ticket.number", "ticket.title", "user.name", "contact.name"].map((token) => (
                <button
                  key={token}
                  type="button"
                  className="wf-lib-it"
                  style={{ padding: "3px 6px", cursor: "pointer" }}
                  onClick={() => insertToken(token)}
                >
                  <span className="wf-hint">{`{${token}}`}</span>
                </button>
              ))}
            </div>
            <div className="wf-hint" style={{ marginTop: 6 }}>
              Preview (sample/literal fields): {preview || "—"}
            </div>
            {placeholderNames.length > 0 ? (
              <div style={{ display: "grid", gap: 8, marginTop: 8 }}>
                <div className="wf-hint">Field values and upstream wiring</div>
                {placeholderNames.map((name) => {
                  const raw = templateFields[name];
                  const ref =
                    raw !== null && typeof raw === "object" && !Array.isArray(raw)
                      ? ((raw as { $ref?: { node?: string; path?: string } }).$ref ?? null)
                      : null;
                  const literal = typeof raw === "string" ? raw : "";
                  const upstream = allNodes.filter((n) => upstreamIds.has(n.id));
                  return (
                    <div key={name} className="wf-f">
                      <label htmlFor={`wf-token-${name}`}>Field {"{"}{name}{"}"}</label>
                      <input
                        id={`wf-token-${name}`}
                        className="wf-fi"
                        placeholder={`Sample value for ${name}`}
                        value={literal}
                        onChange={(e) => {
                          onParam(node.id, "fields", { ...templateFields, [name]: e.target.value });
                        }}
                      />
                      <select
                        className="wf-fi"
                        aria-label={`Wire ${name} from an upstream step`}
                        value={ref ? `${ref.node ?? ""}::${ref.path ?? ""}` : ""}
                        onChange={(e) => {
                          const value = e.target.value;
                          if (!value) {
                            onParam(node.id, "fields", {
                              ...templateFields,
                              [name]: literal || `sample-${name.replace(/\./g, "-")}`,
                            });
                            return;
                          }
                          const [fromNode, path] = value.split("::");
                          onParam(node.id, "fields", {
                            ...templateFields,
                            [name]: { $ref: { node: fromNode, path } },
                          });
                        }}
                      >
                        <option value="">Use the sample/literal value</option>
                        {upstream.flatMap((other) => {
                          const reg = byId.get(other.data.nodeType);
                          return outputPaths(reg?.output_schema).map((path) => (
                            <option key={`${other.id}::${path}`} value={`${other.id}::${path}`}>
                              {other.data.label} ({other.id}) → {path}
                            </option>
                          ));
                        })}
                      </select>
                      {ref ? (
                        <div className="wf-hint">
                          Wired from {ref.node} → {ref.path}. Save validates the step is earlier and the
                          path exists in its output schema.
                        </div>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            ) : null}
            <div className="wf-hint">
              Tokens substitute plain text only. Pick an upstream output to wire live Marula data; no
              expressions or code.
            </div>
          </div>
        ) : null}

        <div className="wf-sec">
          <h4>Connect this step to</h4>
          <select
            className="wf-fi"
            value=""
            aria-label="Connect this step to another step"
            onChange={(e) => {
              if (e.target.value) onConnect(node.id, e.target.value);
            }}
          >
            <option value="">Choose a step…</option>
            {allNodes
              .filter((n) => n.id !== node.id)
              .map((n) => (
                <option key={n.id} value={n.id}>
                  {n.data.label} ({n.id})
                </option>
              ))}
          </select>
          <div className="wf-hint wf-connect-hint">
            A keyboard route to the same connection a drag makes. Use “error” in a label for an
            error branch.
          </div>
        </div>

        <div className="wf-sec">
          <Button variant="destructive" size="sm" onClick={() => onRemove(node.id)}>
            Remove this step
          </Button>
        </div>
      </div>
    </>
  );
}

function FieldControl({
  field,
  value,
  users,
  roles,
  onChange,
  onValidityChange,
}: {
  field: ReturnType<typeof schemaFields>[number];
  value: unknown;
  users: OrgUserOption[];
  roles: RoleOption[];
  onChange: (value: unknown) => void;
  onValidityChange: (invalid: boolean) => void;
}) {
  const id = `wf-f-${field.key}`;
  const activeUsers = users.filter((u) => u.is_active);

  if (field.key === "userIds" || field.key === "approvers") {
    const selected = Array.isArray(value) ? value.map(String) : [];
    if (activeUsers.length > 0) {
      return (
        <div role="group" aria-label={field.label ?? field.key} style={{ display: "grid", gap: 4 }}>
          {activeUsers.map((u) => (
            <label key={u.id} className="wf-check">
              <input
                type="checkbox"
                checked={selected.includes(u.id)}
                onChange={(e) => {
                  const next = e.target.checked
                    ? [...selected, u.id]
                    : selected.filter((id) => id !== u.id);
                  onChange(next);
                }}
              />
              <span className="wf-hint">
                {u.display_name} ({u.email})
              </span>
            </label>
          ))}
          {selected
            .filter((id) => !activeUsers.some((u) => u.id === id))
            .map((id) => (
              <div key={id} style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <span className="wf-hint">{id}</span>
                <Button
                  variant="ghost"
                  size="sm"
                  aria-label={`Remove ${id}`}
                  onClick={() => onChange(selected.filter((item) => item !== id))}
                >
                  Remove
                </Button>
              </div>
            ))}
        </div>
      );
    }
  }

  if (field.key === "assignee") {
    const obj = value !== null && typeof value === "object" ? (value as Record<string, unknown>) : { kind: "any" };
    const kind = typeof obj.kind === "string" ? obj.kind : "any";
    return (
      <div style={{ display: "grid", gap: 6 }}>
        <select
          id={id}
          className="wf-fi"
          value={kind}
          onChange={(e) => onChange({ kind: e.target.value })}
        >
          <option value="any">Any eligible team member</option>
          <option value="subject_owner">Subject owner / assignee</option>
          <option value="starter">Whoever started the run</option>
          <option value="role">Members of a role</option>
          <option value="user">A specific user</option>
        </select>
        {kind === "role" ? (
          roles.length > 0 ? (
            <select
              className="wf-fi"
              aria-label="Assignee role"
              value={String(obj.role ?? "")}
              onChange={(e) => onChange({ kind: "role", role: e.target.value })}
            >
              <option value="">Choose a role…</option>
              {roles.map((r) => (
                <option key={r.id} value={r.name}>
                  {r.name}
                </option>
              ))}
            </select>
          ) : (
            <input
              className="wf-fi"
              aria-label="Assignee role"
              placeholder="Role name or key, e.g. Technician"
              value={String(obj.role ?? "")}
              onChange={(e) => onChange({ kind: "role", role: e.target.value })}
            />
          )
        ) : null}
        {kind === "user" ? (
          activeUsers.length > 0 ? (
            <select
              className="wf-fi"
              aria-label="Assignee user"
              value={String(obj.userId ?? "")}
              onChange={(e) => onChange({ kind: "user", userId: e.target.value })}
            >
              <option value="">Choose a person…</option>
              {activeUsers.map((u) => (
                <option key={u.id} value={u.id}>
                  {u.display_name} ({u.email})
                </option>
              ))}
            </select>
          ) : (
            <input
              className="wf-fi wf-fi-mono"
              aria-label="Assignee user id"
              placeholder="User id from Settings → Team"
              value={String(obj.userId ?? "")}
              onChange={(e) => onChange({ kind: "user", userId: e.target.value })}
            />
          )
        ) : null}
      </div>
    );
  }

  switch (field.kind) {
    case "boolean":
      return (
        <label className="wf-check">
          <input id={id} type="checkbox" checked={value === true} onChange={(e) => onChange(e.target.checked)} />
          <span className="wf-hint">{value === true ? "On" : "Off"}</span>
        </label>
      );
    case "enum":
      return (
        <select id={id} className="wf-fi" value={value === undefined ? "" : String(value)} onChange={(e) => onChange(e.target.value)}>
          <option value="">Choose…</option>
          {(field.schema.enum ?? []).map((opt) => (
            <option key={String(opt)} value={String(opt)}>
              {String(opt)}
            </option>
          ))}
        </select>
      );
    case "const":
      return (
        <input id={id} className="wf-fi" value={String(field.schema.const)} readOnly />
      );
    case "integer":
    case "number":
      return (
        <input
          id={id}
          type="number"
          className="wf-fi"
          value={typeof value === "number" ? value : ""}
          onChange={(e) => onChange(e.target.value === "" ? undefined : Number(e.target.value))}
        />
      );
    case "array": {
      const items = (field.schema as { items?: { type?: string } }).items;
      if (items?.type === "string") {
        const values = Array.isArray(value) ? value.map(String) : [];
        return <StringListFieldInput id={id} values={values} onChange={onChange} />;
      }
      return (
        <JsonFieldTextarea
          id={id}
          value={value}
          onChange={onChange}
          placeholder="[]"
          onValidityChange={onValidityChange}
        />
      );
    }
    case "object":
    case "unknown":
      return (
        <JsonFieldTextarea
          id={id}
          value={value}
          onChange={onChange}
          placeholder="{}"
          onValidityChange={onValidityChange}
        />
      );
    case "text":
      return (
        <textarea
          id={id}
          className="wf-fi wf-fi-area"
          value={value === undefined ? "" : String(value)}
          onChange={(e) => onChange(e.target.value)}
        />
      );
    default:
      return (
        <input
          id={id}
          className={field.kind === "uuid" ? "wf-fi wf-fi-mono" : "wf-fi"}
          value={value === undefined ? "" : String(value)}
          onChange={(e) => onChange(e.target.value)}
        />
      );
  }
}


function StringListFieldInput({
  id,
  values,
  onChange,
}: {
  id: string;
  values: string[];
  onChange: (value: string[]) => void;
}) {
  return (
    <div style={{ display: "grid", gap: 4 }}>
      {values.map((value, index) => (
        <div key={index} style={{ display: "flex", alignItems: "center", gap: 6 }}>
          <input
            id={index === 0 ? id : undefined}
            className="wf-fi"
            value={value}
            onChange={(e) => {
              const next = [...values];
              next[index] = e.target.value;
              onChange(next);
            }}
          />
          <Button
            variant="ghost"
            size="sm"
            aria-label={`Remove item ${index + 1}`}
            onClick={() => onChange(values.filter((_, i) => i !== index))}
          >
            Remove
          </Button>
        </div>
      ))}
      <Button variant="secondary" size="sm" onClick={() => onChange([...values, ""])}>
        Add item
      </Button>
    </div>
  );
}

function JsonFieldTextarea({
  id,
  value,
  onChange,
  placeholder,
  onValidityChange,
}: {
  id: string;
  value: unknown;
  onChange: (value: unknown) => void;
  placeholder: string;
  onValidityChange?: (invalid: boolean) => void;
}) {
  const serialized = value === undefined ? "" : JSON.stringify(value, null, 2);
  const [text, setText] = useState(serialized);
  const [error, setError] = useState<string | null>(null);
  const validityRef = useRef(onValidityChange);
  validityRef.current = onValidityChange;
  useEffect(() => {
    setText(serialized);
    setError(null);
    validityRef.current?.(false);
  }, [serialized]);
  return (
    <>
      <textarea
        id={id}
        className="wf-fi wf-fi-area wf-fi-mono"
        value={text}
        placeholder={placeholder}
        onChange={(e) => {
          const raw = e.target.value;
          setText(raw);
          if (raw.trim() === "") {
            setError(null);
            validityRef.current?.(false);
            onChange(undefined);
            return;
          }
          try {
            onChange(JSON.parse(raw));
            setError(null);
            validityRef.current?.(false);
          } catch {
            setError("Enter valid JSON.");
            validityRef.current?.(true);
          }
        }}
      />
      {error ? (
        <span className="wf-hint" role="alert" style={{ color: "var(--m-danger)" }}>
          {error}
        </span>
      ) : null}
    </>
  );
}
