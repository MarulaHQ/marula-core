// The canvas's reads and writes over the workflow surface.
//
// Purpose: one place that talks to core-api for the canvas — the node registry
// (the palette + the properties panel's schemas), the workflow document
// (load/save), and the rule dry-run. It reuses the app's singleton client so
// bearer auth rides every call.
//
// The document endpoints are newer than the committed OpenAPI pin, so the
// generated client does not yet type them; the calls below go through the same
// transport (`api.api`) with a local path cast until the next pin regen, at
// which point this file's cast can be deleted and the generated types used
// directly. Nothing else about the transport changes.
//
// Non-purpose: no business logic and no caching. The canvas owns its view
// state; this owns request/response shapes.

import { api } from "../../lib/api";
import type { WorkflowDocumentDoc } from "./document";

/** Minimal surface of the generated client, for paths not yet in the pin. */
interface UntypedClient {
  GET(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
  POST(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
  PATCH(path: string, opts?: unknown): Promise<{ data?: unknown; error?: unknown }>;
}

const client = api.api as unknown as UntypedClient;

/** One first-party registry node, as `GET /api/workflows/nodes` returns it. */
export interface RegistryNodeView {
  id: string;
  label: string;
  agent_description: string;
  family: "trigger" | "decision" | "condition" | "action" | "control" | "value";
  tier: "A" | "B" | "C";
  idempotent: boolean;
  audience: "human" | "ai" | "both";
  executor: string;
  input_schema: Record<string, unknown>;
  output_schema: Record<string, unknown>;
  emits: string[];
  executable: boolean;
  help?: NodeHelp;
}

export interface NodeFieldHelp {
  key: string;
  label: string;
  help: string;
  placeholder?: string;
  example?: unknown;
}

export interface NodeHelp {
  summary: string;
  when_to_use: string;
  when_not_to_use?: string;
  category: string;
  keywords: string[];
  docs_anchor: string;
  fields: NodeFieldHelp[];
  output_hint?: string;
  repeat_safety: string;
  setup: string[];
  ai_note?: string;
}

export interface NodeCatalogueView {
  version: string;
  digest: string;
  node_count: number;
  nodes: RegistryNodeView[];
}

/** One workflow document row, as the CRUD endpoints return it. */
export interface WorkflowDocumentView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  revision: number;
  /** `"ticket"` or `"board"` — the subject tier the document runs against. */
  subject_kind: string;
  created_by: string | null;
  definition: WorkflowDocumentDoc;
  owner_user_id?: string | null;
  template_key?: string | null;
  template_version?: number | null;
  forked_from?: string | null;
  archived_at?: string | null;
  paused_at?: string | null;
  lifecycle_state?: string;
  setup_missing?: string[];
  update_available?: boolean;
  blocked_reason?: string | null;
  latest_template_version?: number | null;
}

export interface TemplateInstallSummary {
  workflow_id: string;
  name: string;
  enabled: boolean;
  lifecycle_state: string;
  installed_version: number;
  latest_version: number;
  update_available: boolean;
}

export interface WorkflowTemplateView {
  key: string;
  version: number;
  name: string;
  description: string;
  category: string;
  tags: string[];
  subject_kind: string;
  trigger_kind: string;
  trigger_event: string | null;
  execution_mode: string;
  ai_requirements: string[];
  deterministic_fallback: string | null;
  required_setup: string[];
  inputs: unknown[];
  steps: string[];
  version_notes: string;
  install_by_default: boolean;
  external_side_effects: boolean;
  document: WorkflowDocumentDoc;
  installed: TemplateInstallSummary[];
}

export interface TemplateCatalogueView {
  templates: WorkflowTemplateView[];
  catalogue_digest: string;
  capabilities: Record<string, unknown>;
}

export interface TemplateDetailView extends WorkflowTemplateView {
  capabilities: Record<string, unknown>;
}

export interface TemplateUpdatePreview {
  workflow_id: string;
  template_key: string;
  template_name: string;
  installed_version: number;
  latest_version: number;
  customized: boolean;
  update_available: boolean;
  dismissed: boolean;
  diff: { op: string; path: string; before?: unknown; after?: unknown }[];
  latest_document: WorkflowDocumentDoc;
  merge_conflicts?: string[];
  merge_error?: string | null;
}

export interface WorkflowTaskView {
  id: string;
  run_id: string;
  rule_id: string | null;
  node_id: string;
  title: string;
  instructions: string | null;
  assignee_kind: string;
  assignee_user_id: string | null;
  assignee_role: string | null;
  subject_kind: string | null;
  subject_id: string | null;
  client_id: string | null;
  status: string;
  overdue: boolean;
  due_at: string | null;
  expires_at: string;
  form: { key: string; label?: string; type: string; required?: boolean; options?: string[]; description?: string }[];
  checklist: string[];
  evidence: { requireNote?: boolean; minAttachments?: number; requiredFields?: string[] };
  created_at: string;
  completed_at?: string | null;
  completion_note?: string | null;
  waiver_reason?: string | null;
}

export interface WorkflowDocumentListView {
  documents: WorkflowDocumentView[];
}

/** The rule-builder's dry-run response, reused so the canvas never invents a
 * second way to test (spec F). */
export interface AutomationTestRunResponse {
  rule_id: string;
  sampled_count: number;
  matched_count: number;
  matches: { ticket_id: string; number: string; title: string; assignee_id: string | null }[];
  actions_preview: unknown;
}

export class CanvasApiError extends Error {
  readonly status?: number;
  readonly reason?: string;
  constructor(message: string, status?: number, reason?: string) {
    super(message);
    this.name = "CanvasApiError";
    this.status = status;
    this.reason = reason;
  }
}

function reasonOf(error: unknown): string | undefined {
  const body = error as { error?: { reason?: unknown } } | undefined;
  const reason = body?.error?.reason;
  return typeof reason === "string" ? reason : undefined;
}

function messageOf(error: unknown, fallback: string): string {
  const body = error as { error?: { message?: unknown; detail?: unknown } } | undefined;
  const message = body?.error?.message ?? body?.error?.detail;
  return typeof message === "string" && message.length > 0 ? message : fallback;
}

/** The palette + panel schemas: the registry, human audience, every tier. */
export async function fetchCatalogue(): Promise<NodeCatalogueView> {
  const { data, error } = await client.GET("/api/v1/workflows/nodes", {
    params: { query: { audience: "human" } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load the step catalogue."), 0, reasonOf(error));
  }
  return data as NodeCatalogueView;
}

export async function listWorkflowDocuments(): Promise<WorkflowDocumentView[]> {
  const { data, error } = await client.GET("/api/v1/workflows/documents", {});
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load workflows."), 0, reasonOf(error));
  }
  return (data as WorkflowDocumentListView).documents;
}

export async function getWorkflowDocument(id: string): Promise<WorkflowDocumentView> {
  const { data, error } = await client.GET("/api/v1/workflows/documents/{id}", {
    params: { path: { id } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not open the workflow."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function createWorkflowDocument(input: {
  name: string;
  trigger_event: string;
  subject_kind?: string;
  definition: WorkflowDocumentDoc;
}): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/documents", { body: input });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not save the workflow."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function updateWorkflowDocument(
  id: string,
  input: {
    name?: string;
    trigger_event?: string;
    subject_kind?: string;
    definition?: WorkflowDocumentDoc;
    enabled?: boolean;
    owner_user_id?: string;
    expected_revision?: number;
  },
): Promise<WorkflowDocumentView> {
  const { data, error } = await client.PATCH("/api/v1/workflows/documents/{id}", {
    params: { path: { id } },
    body: input,
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not save the workflow."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}


export interface OrgUserOption {
  id: string;
  display_name: string;
  email: string;
  org_role?: string | null;
  is_active: boolean;
}

export interface RoleOption {
  id: string;
  name: string;
  builtin?: string | null;
}

export async function listOrgUsers(): Promise<OrgUserOption[]> {
  const users: OrgUserOption[] = [];
  let offset = 0;
  const limit = 200;
  for (;;) {
    const { data, error } = await client.GET("/api/v1/org/users", {
      params: { query: { limit, offset } },
    });
    if (error !== undefined || data === undefined) {
      throw new CanvasApiError(messageOf(error, "Could not load the team directory."), 0, reasonOf(error));
    }
    const page = data as { users?: OrgUserOption[]; total?: number };
    const batch = page.users ?? [];
    users.push(...batch);
    offset += batch.length;
    const total = typeof page.total === "number" ? page.total : users.length;
    if (batch.length === 0 || offset >= total) break;
  }
  return users;
}

export async function listWorkflowRoles(): Promise<RoleOption[]> {
  const { data, error } = await client.GET("/api/v1/roles", {});
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load roles."), 0, reasonOf(error));
  }
  return (data as { roles: RoleOption[] }).roles;
}

export async function getWorkflowCapabilities(): Promise<Record<string, unknown>> {
  const { data, error } = await client.GET("/api/v1/workflows/capabilities", {});
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load channel capabilities."), 0, reasonOf(error));
  }
  return (data as { capabilities: Record<string, unknown> }).capabilities;
}

export async function listWorkflowTemplates(): Promise<TemplateCatalogueView> {
  const { data, error } = await client.GET("/api/v1/workflows/templates", {});
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load workflow templates."), 0, reasonOf(error));
  }
  return data as TemplateCatalogueView;
}

export async function getWorkflowTemplate(key: string): Promise<TemplateDetailView> {
  const { data, error } = await client.GET("/api/v1/workflows/templates/{key}", {
    params: { path: { key } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load the template."), 0, reasonOf(error));
  }
  return data as TemplateDetailView;
}

export async function useWorkflowTemplate(key: string, name?: string): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/templates/{key}/use", {
    params: { path: { key } },
    body: { name: name ?? null },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not create a workflow from the template."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function forkWorkflow(id: string, name?: string): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/fork", {
    params: { path: { id } },
    body: { name: name ?? null },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not fork the workflow."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function archiveWorkflow(id: string): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/archive", {
    params: { path: { id } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not archive the workflow."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function restoreWorkflow(id: string): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/restore", {
    params: { path: { id } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not restore the workflow."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function confirmWorkflowSetup(id: string, enable: boolean): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/setup/confirm", {
    params: { path: { id } },
    body: { enable },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not confirm workflow setup."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function getTemplateUpdatePreview(id: string): Promise<TemplateUpdatePreview> {
  const { data, error } = await client.GET("/api/v1/workflows/documents/{id}/template-update", {
    params: { path: { id } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load the template update."), 0, reasonOf(error));
  }
  return data as TemplateUpdatePreview;
}

export async function applyTemplateUpdate(
  id: string,
  mode: "apply" | "reset",
): Promise<WorkflowDocumentView> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/template-update/apply", {
    params: { path: { id } },
    body: { mode },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not apply the template update."), 0, reasonOf(error));
  }
  return data as WorkflowDocumentView;
}

export async function dismissTemplateUpdate(id: string, version?: number): Promise<void> {
  const { error } = await client.POST("/api/v1/workflows/documents/{id}/template-update/dismiss", {
    params: { path: { id } },
    body: { version: version ?? null },
  });
  if (error !== undefined) {
    throw new CanvasApiError(messageOf(error, "Could not dismiss the update."), 0, reasonOf(error));
  }
}

export async function listWorkflowTasks(params?: {
  status?: string;
  history?: boolean;
  overdue?: boolean;
  subject_kind?: string;
  subject_id?: string;
  workflow_id?: string;
  run_id?: string;
}): Promise<{ tasks: WorkflowTaskView[]; overdue_count: number }> {
  const { data, error } = await client.GET("/api/v1/workflow-tasks", {
    params: { query: params ?? {} },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load your tasks."), 0, reasonOf(error));
  }
  return data as { tasks: WorkflowTaskView[]; overdue_count: number };
}

export async function completeWorkflowTask(
  id: string,
  input: { note?: string; fields?: Record<string, unknown>; files?: string[] },
): Promise<void> {
  const { error } = await client.POST("/api/v1/workflow-tasks/{id}/complete", {
    params: { path: { id } },
    body: input,
  });
  if (error !== undefined) {
    throw new CanvasApiError(messageOf(error, "Could not complete the task."), 0, reasonOf(error));
  }
}

export async function waiveWorkflowTask(id: string, reason: string): Promise<void> {
  const { error } = await client.POST("/api/v1/workflow-tasks/{id}/waive", {
    params: { path: { id } },
    body: { reason },
  });
  if (error !== undefined) {
    throw new CanvasApiError(messageOf(error, "Could not waive the task."), 0, reasonOf(error));
  }
}

export async function simulateWorkflow(
  id: string,
  input?: { subject_kind?: string; subject_id?: string; inputs?: Record<string, unknown>; include_ai?: boolean },
): Promise<{ mode: string; uses_ai: boolean; steps: unknown[]; effects: unknown[]; human_tasks: unknown[]; ai_steps: unknown[]; warnings: string[] }> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/simulate", {
    params: { path: { id } },
    body: input ?? {},
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "The simulation failed."), 0, reasonOf(error));
  }
  return data as { mode: string; uses_ai: boolean; steps: unknown[]; effects: unknown[]; human_tasks: unknown[]; ai_steps: unknown[]; warnings: string[] };
}


export interface ApplicableWorkflowInput {
  key: string;
  label?: string | null;
  type: "text" | "long_text" | "number" | "boolean" | "date" | "select" | "user" | string;
  required: boolean;
  description?: string | null;
  options?: string[];
  default?: unknown;
}

export interface ApplicableWorkflowView {
  id: string;
  name: string;
  trigger_event: string;
  subject_kind: string;
  trigger_filter: Record<string, unknown>;
  execution_mode: string;
  uses_ai: boolean;
  ai_nodes: unknown[];
  inputs?: ApplicableWorkflowInput[];
}

export async function listApplicableWorkflows(subjectKind: string, subjectId: string): Promise<ApplicableWorkflowView[]> {
  const { data, error } = await client.GET("/api/v1/workflows/applicable", {
    params: { query: { subject_kind: subjectKind, subject_id: subjectId } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not load applicable workflows."), 0, reasonOf(error));
  }
  return (data as { workflows: ApplicableWorkflowView[] }).workflows;
}

export interface ManualRunInvite {
  setup_token: string;
  expires_at: string;
}

export async function runWorkflowDocument(
  id: string,
  input: {
    subject_kind: string;
    subject_id?: string;
    inputs?: Record<string, unknown>;
    idempotency_key?: string;
  },
): Promise<{
  workflow_id: string;
  status: string;
  subject_id?: string | null;
  invite?: ManualRunInvite | null;
}> {
  const { data, error } = await client.POST("/api/v1/workflows/documents/{id}/run", {
    params: { path: { id } },
    body: input,
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "Could not start the workflow."), 0, reasonOf(error));
  }
  return data as {
    workflow_id: string;
    status: string;
    subject_id?: string | null;
    invite?: ManualRunInvite | null;
  };
}

/** The simple-tier dry-run, the only test path the canvas reuses. */
export async function testRunRule(ruleId: string): Promise<AutomationTestRunResponse> {
  const { data, error } = await client.POST("/api/v1/automation-rules/{id}/test-run", {
    params: { path: { id: ruleId } },
  });
  if (error !== undefined || data === undefined) {
    throw new CanvasApiError(messageOf(error, "The test run failed."), 0, reasonOf(error));
  }
  return data as AutomationTestRunResponse;
}
