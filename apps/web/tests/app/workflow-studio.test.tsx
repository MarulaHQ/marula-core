// Workflow Studio surfaces (#539): template gallery search/preview/duplicate,
// human-task inbox completion, record workflow panel, and the advanced
// condition/branch editor over the same WorkflowDocument.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { AuthProvider } from "../../lib/api";
import WorkflowTemplatesPage from "../../app/automations/templates/page";
import WorkflowTasksPage from "../../app/automations/tasks/page";
import { RecordWorkflowPanel } from "../../components/workflow-studio/record-workflow-panel";
import { AdvancedView, BuildWithAiPanel, TemplateUpdatePanel } from "../../app/automations/canvas/StudioPanels";
import type { WorkflowDocumentDoc } from "../../lib/workflow-canvas/document";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

const pushMock = vi.fn();
vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: pushMock }),
  usePathname: () => "/automations/templates",
}));

const DOC: WorkflowDocumentDoc = {
  version: "1",
  nodes: [
    { id: "end", node_type: "flow.stop", params: {} },
  ],
  edges: [],
  loop_max_depth: 1,
};

function template(overrides: Record<string, unknown> = {}) {
  return {
    key: "starter-urgent-ticket",
    version: 1,
    name: "Urgent ticket starter",
    description: "Raise priority and notify the team.",
    category: "starter",
    tags: ["ticket", "urgent"],
    subject_kind: "ticket",
    trigger_kind: "event",
    trigger_event: "ticket.created",
    execution_mode: "deterministic",
    ai_requirements: [],
    deterministic_fallback: null,
    required_setup: [],
    inputs: [],
    steps: ["Raise priority", "Notify the team"],
    version_notes: "",
    install_by_default: true,
    external_side_effects: true,
    document: DOC,
    installed: [
      {
        workflow_id: "wf-1",
        name: "Urgent ticket starter",
        enabled: false,
        lifecycle_state: "paused",
        installed_version: 1,
        latest_version: 1,
        update_available: false,
      },
    ],
    ...overrides,
  };
}

function setupApi(): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  mock.on("GET", "/api/v1/workflows/templates", () => ({
    json: {
      templates: [
        template(),
        template({
          key: "example-ai-triage",
          name: "AI triage with human review",
          description: "Classify urgency with an AI decision surface, then ask a person to review.",
          category: "ai",
          tags: ["ai", "triage"],
          execution_mode: "ai_augmented",
          ai_requirements: ["ai_decision_surface"],
          deterministic_fallback: "Raise priority and notify the team",
          install_by_default: false,
          installed: [],
        }),
      ],
      catalogue_digest: "digest-1234567890",
      capabilities: {},
    },
  }));
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
  pushMock.mockReset();
});

describe("template gallery", () => {
  it("shows deterministic/AI mode badges, filters by search, and previews fallback", async () => {
    setupApi();
    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("Urgent ticket starter");
    expect(screen.getByText("AI triage with human review")).toBeInTheDocument();
    expect(screen.getAllByText("Deterministic").length).toBeGreaterThan(0);
    expect(screen.getByText("AI-assisted")).toBeInTheDocument();
    expect(screen.getAllByText("Trigger:").length).toBeGreaterThan(0);
    expect(screen.getAllByText("Ticket created").length).toBeGreaterThan(0);

    fireEvent.change(screen.getByLabelText("Search templates"), {
      target: { value: "triage" },
    });
    expect(screen.queryByText("Urgent ticket starter")).not.toBeInTheDocument();
    expect(screen.getByText("AI triage with human review")).toBeInTheDocument();

    await userEvent.click(screen.getByTestId("template-preview-example-ai-triage"));
    const dialog = await screen.findByTestId("template-preview-dialog");
    expect(dialog).toHaveTextContent("Deterministic fallback: Raise priority and notify the team");
    expect(dialog).toHaveTextContent("Classify urgency with an AI decision surface");
    cleanup();
  });

  it("duplicates an installed workflow through the fork endpoint", async () => {
    const mock = setupApi();
    mock.on("POST", "/api/v1/workflows/documents/wf-1/fork", () => ({
      json: {
        ...template().installed[0],
        id: "wf-forked",
        name: "Urgent ticket starter (copy)",
        definition: DOC,
        trigger_event: "ticket.created",
        subject_kind: "ticket",
        revision: 1,
      },
    }));
    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("Urgent ticket starter");
    fireEvent.click(screen.getByTestId("template-duplicate-starter-urgent-ticket"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-1/fork").length).toBe(1);
      expect(pushMock).toHaveBeenCalledWith("/automations/canvas?rule=wf-forked");
    });
    cleanup();
  });

  it("creates a draft from a template and navigates to the canvas", async () => {
    const mock = setupApi();
    mock.on("POST", "/api/v1/workflows/templates/example-ai-triage/use", () => ({
      json: {
        ...template().installed[0],
        id: "wf-new",
        lifecycle_state: "draft",
        definition: DOC,
        trigger_event: "ticket.created",
        subject_kind: "ticket",
        revision: 1,
      },
    }));
    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("AI triage with human review");
    fireEvent.click(screen.getByTestId("template-use-example-ai-triage"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/templates/example-ai-triage/use").length).toBe(1);
      expect(pushMock).toHaveBeenCalledWith("/automations/canvas?rule=wf-new");
    });
    cleanup();
  });
});

describe("human-task inbox", () => {
  const task = {
    id: "task-1",
    run_id: "run-1",
    rule_id: "rule-1",
    node_id: "review",
    title: "Review the AI suggestion",
    instructions: "Check the suggested priority.",
    assignee_kind: "any",
    assignee_user_id: null,
    assignee_role: null,
    subject_kind: "ticket",
    subject_id: "ticket-1",
    client_id: null,
    status: "open",
    overdue: true,
    due_at: null,
    expires_at: "2026-12-31T00:00:00Z",
    form: [{ key: "outcome", label: "Outcome", type: "text", required: true, description: "Result" }],
    checklist: ["Confirm priority"],
    evidence: { requireNote: true },
    created_at: "2026-12-30T00:00:00Z",
  };

  it("completes a task with a note and structured field", async () => {
    const mock = setupMockForTasks();
    mock.on("POST", "/api/v1/workflow-tasks/task-1/complete", () => ({ status: 204 }));
    render(
      <AuthProvider>
        <WorkflowTasksPage />
      </AuthProvider>,
    );
    await screen.findByText("Review the AI suggestion");
    expect(screen.getAllByText(/overdue/i).length).toBeGreaterThan(0);
    fireEvent.change(screen.getByPlaceholderText("What did you do, check or find?"), {
      target: { value: "Reviewed and confirmed" },
    });
    fireEvent.change(screen.getByPlaceholderText("Result"), {
      target: { value: "p1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Complete task" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflow-tasks/task-1/complete").length).toBe(1);
    });
    expect(mock.lastBody("POST", "/api/v1/workflow-tasks/task-1/complete")).toMatchObject({
      note: "Reviewed and confirmed",
      fields: { outcome: "p1" },
    });
    cleanup();
  });

  it("serializes checkbox and number fields with their JSON types", async () => {
    const typedTask = {
      ...task,
      id: "task-typed",
      evidence: { requireNote: false },
      form: [
        { key: "approved", label: "Approved", type: "checkbox", required: true },
        { key: "hours", label: "Hours", type: "number", required: true },
      ],
    };
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [typedTask], overdue_count: 0 },
    }));
    mock.on("POST", "/api/v1/workflow-tasks/task-typed/complete", () => ({ status: 204 }));
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTasksPage />
      </AuthProvider>,
    );
    await screen.findByText("Review the AI suggestion");
    fireEvent.click(screen.getByRole("checkbox", { name: /Approved/ }));
    fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "2.5" } });
    fireEvent.click(screen.getByRole("button", { name: "Complete task" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflow-tasks/task-typed/complete").length).toBe(1);
    });
    expect(mock.lastBody("POST", "/api/v1/workflow-tasks/task-typed/complete")).toMatchObject({
      fields: { approved: true, hours: 2.5 },
    });
    cleanup();
  });

  it("shows the empty state when no tasks are assigned", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({ json: { tasks: [], overdue_count: 0 } }));
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTasksPage />
      </AuthProvider>,
    );
    expect(await screen.findByText("Nothing is assigned to you right now.")).toBeInTheDocument();
    cleanup();
  });

  it("reports a failed completion and succeeds on retry", async () => {
    const mock = setupMockForTasks();
    let attempts = 0;
    mock.on("POST", "/api/v1/workflow-tasks/task-1/complete", () => {
      attempts += 1;
      if (attempts === 1) {
        return { status: 500, json: { error: { message: "The completion was rejected." } } };
      }
      return { status: 204 };
    });
    render(
      <AuthProvider>
        <WorkflowTasksPage />
      </AuthProvider>,
    );
    await screen.findByText("Review the AI suggestion");
    fireEvent.change(screen.getByPlaceholderText("What did you do, check or find?"), {
      target: { value: "First try" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Complete task" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The completion was rejected.");
    fireEvent.click(screen.getByRole("button", { name: "Complete task" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflow-tasks/task-1/complete").length).toBe(2);
    });
    await waitFor(() => {
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    });
    cleanup();
  });

  it("shows a load error and loads tasks after Retry", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    let requests = 0;
    mock.on("GET", "/api/v1/workflow-tasks", () => {
      requests += 1;
      if (requests === 1) {
        return { status: 500, json: { error: { message: "Tasks are unavailable." } } };
      }
      return { json: { tasks: [task], overdue_count: 1 } };
    });
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTasksPage />
      </AuthProvider>,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("Tasks are unavailable.");
    fireEvent.click(screen.getByTestId("workflow-tasks-retry"));
    expect(await screen.findByText("Review the AI suggestion")).toBeInTheDocument();
    cleanup();
  });

  it("marks evidence-required fields and the note control as required", async () => {
    const evidenceTask = {
      ...task,
      id: "task-evidence",
      evidence: { requireNote: true, requiredFields: ["outcome"] },
      form: [{ key: "outcome", label: "Outcome", type: "text", required: false }],
    };
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [evidenceTask], overdue_count: 0 },
    }));
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTasksPage />
      </AuthProvider>,
    );
    await screen.findByText("Review the AI suggestion");
    const outcome = screen.getByLabelText(/Outcome/);
    expect(outcome).toHaveAttribute("aria-required", "true");
    expect(screen.getByText(/Outcome \*/)).toBeInTheDocument();
    expect(screen.getByPlaceholderText("What did you do, check or find?")).toHaveAttribute(
      "aria-required",
      "true",
    );
    cleanup();
  });

  function setupMockForTasks(): MockApi {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [task], overdue_count: 1 },
    }));
    mock.install();
    return mock;
  }
});

describe("record workflow panel", () => {
  it("lists applicable manual workflows and runs one on the record", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-manual",
            name: "Triage this ticket",
            trigger_event: "trigger.manual",
            subject_kind: "ticket",
            trigger_filter: {},
            execution_mode: "deterministic",
            uses_ai: false,
            ai_nodes: [],
          },
        ],
      },
    }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({ json: { tasks: [], overdue_count: 0 } }));
    mock.on("POST", "/api/v1/workflows/documents/wf-manual/run", () => ({
      json: { workflow_id: "wf-manual", status: "queued" },
    }));
    mock.install();
    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="ticket" subjectId="ticket-9" />
      </AuthProvider>,
    );
    await screen.findByText("Triage this ticket");
    expect(screen.getByText("Deterministic")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-manual/run").length).toBe(1);
    });
    expect(mock.lastBody("POST", "/api/v1/workflows/documents/wf-manual/run")).toMatchObject({
      subject_kind: "ticket",
      subject_id: "ticket-9",
    });
    cleanup();
  });

  it("explains when the viewer cannot run manual workflows", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: { ...ME_FIXTURE, permissions: [] } }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-manual",
            name: "Triage this ticket",
            trigger_event: "trigger.manual",
            subject_kind: "ticket",
            trigger_filter: {},
            execution_mode: "deterministic",
            uses_ai: false,
            ai_nodes: [],
          },
        ],
      },
    }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({ json: { tasks: [], overdue_count: 0 } }));
    mock.install();
    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="ticket" subjectId="ticket-9" />
      </AuthProvider>,
    );
    expect(await screen.findByText("Needs Admin edit permission")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Run now" })).not.toBeInTheDocument();
    cleanup();
  });

  it("collects required inputs before starting a manual run", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-inputs",
            name: "Close the month",
            trigger_event: "trigger.manual",
            subject_kind: "ticket",
            trigger_filter: {},
            execution_mode: "deterministic",
            uses_ai: false,
            ai_nodes: [],
            inputs: [
              { key: "period", label: "Period", type: "text", required: true },
              { key: "count", label: "Count", type: "number", required: false },
            ],
          },
        ],
      },
    }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({ json: { tasks: [], overdue_count: 0 } }));
    mock.on("POST", "/api/v1/workflows/documents/wf-inputs/run", () => ({
      json: { workflow_id: "wf-inputs", status: "queued" },
    }));
    mock.install();
    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="ticket" subjectId="ticket-9" />
      </AuthProvider>,
    );
    await screen.findByText("Close the month");
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    expect(screen.getByLabelText(/Period/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));
    expect(screen.getByRole("alert")).toHaveTextContent('Input "Period" is required.');
    expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-inputs/run").length).toBe(0);
    fireEvent.change(screen.getByLabelText(/Period/), { target: { value: "2026-12" } });
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-inputs/run").length).toBe(1);
    });
    expect(mock.lastBody("POST", "/api/v1/workflows/documents/wf-inputs/run")).toMatchObject({
      subject_kind: "ticket",
      subject_id: "ticket-9",
      inputs: { period: "2026-12" },
    });
    cleanup();
  });
});

describe("advanced editor", () => {
  it("edits the If-this condition and branch labels on the same document", async () => {
    const doc: WorkflowDocumentDoc = {
      version: "1",
      nodes: [
        { id: "check", node_type: "field.equals", params: { field: "priority", value: "p1" } },
        { id: "branch", node_type: "flow.branch", params: { condition: "check" } },
        { id: "end", node_type: "flow.stop", params: {} },
      ],
      edges: [
        { from: "check", to: "branch" },
        { from: "branch", to: "end", label: "true" },
      ],
      loop_max_depth: 1,
    };
    const onApply = vi.fn();
    render(<AdvancedView doc={doc} issues={[]} onApply={onApply} />);

    fireEvent.change(screen.getByTestId("advanced-condition-field-check"), {
      target: { value: "category" },
    });
    const json = screen.getByTestId("workflow-advanced-json") as HTMLTextAreaElement;
    expect(json.value).toContain('"field": "category"');

    const branch = screen.getByTestId("advanced-branch-branch");
    const truePath = branch.querySelector('input.wf-fi') as HTMLInputElement;
    fireEvent.change(truePath, { target: { value: "escalate" } });
    expect((screen.getByTestId("workflow-advanced-json") as HTMLTextAreaElement).value).toContain(
      '"trueLabel": "escalate"',
    );

    fireEvent.click(screen.getByTestId("workflow-advanced-apply"));
    expect(onApply).toHaveBeenCalledTimes(1);
    const applied = onApply.mock.calls[0]![0] as WorkflowDocumentDoc;
    expect(applied.nodes.find((n) => n.id === "check")?.params.field).toBe("category");
    expect(applied.nodes.find((n) => n.id === "branch")?.params.trueLabel).toBe("escalate");
    expect(applied.edges.find((e) => e.from === "branch" && e.to === "end")?.label).toBe("escalate");
    cleanup();
  });

  it("refuses non-document JSON and keeps the typed text without rewriting it", async () => {
    const onApply = vi.fn();
    render(<AdvancedView doc={DOC} issues={[]} onApply={onApply} />);
    const json = screen.getByTestId("workflow-advanced-json") as HTMLTextAreaElement;
    fireEvent.change(json, { target: { value: "{}" } });
    expect(screen.getByRole("alert")).toHaveTextContent("workflow document");
    expect(screen.getByTestId("workflow-advanced-apply")).toBeDisabled();
    fireEvent.change(json, { target: { value: "[]" } });
    expect(screen.getByTestId("workflow-advanced-apply")).toBeDisabled();
    expect(onApply).not.toHaveBeenCalled();
    cleanup();
  });

  it("shows a template update diff and resets to default", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents/wf-1/template-update", () => ({
      json: {
        workflow_id: "wf-1",
        template_key: "starter-urgent-ticket",
        template_name: "Urgent ticket starter",
        installed_version: 1,
        latest_version: 2,
        customized: true,
        update_available: true,
        dismissed: false,
        diff: [
          { op: "change", path: "nodes/raise/params/priority" },
          { op: "add", path: "nodes/extra" },
        ],
        latest_document: DOC,
      },
    }));
    mock.on("POST", "/api/v1/workflows/documents/wf-1/template-update/apply", ({ body }) => {
      expect(body).toMatchObject({ mode: "reset" });
      return { json: { id: "wf-1", revision: 3 } };
    });
    mock.install();
    const onApplied = vi.fn();
    render(
      <AuthProvider>
        <TemplateUpdatePanel
          workflowId="wf-1"
          onApplied={onApplied}
          onDismissed={vi.fn()}
          onClose={vi.fn()}
        />
      </AuthProvider>,
    );
    const panel = await screen.findByTestId("workflow-update-panel");
    expect(panel).toHaveTextContent("Installed v1 · latest v2 · this copy has local edits");
    expect(panel).toHaveTextContent("change nodes/raise/params/priority");
    fireEvent.click(screen.getByTestId("workflow-update-reset"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-1/template-update/apply").length).toBe(1);
      expect(onApplied).toHaveBeenCalled();
    });
    cleanup();
  });
  it("shows an invalid merge error and keeps reset available", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents/wf-1/template-update", () => ({
      json: {
        workflow_id: "wf-1",
        template_key: "starter-urgent-ticket",
        template_name: "Urgent ticket starter",
        installed_version: 1,
        latest_version: 2,
        customized: true,
        update_available: true,
        dismissed: false,
        diff: [],
        latest_document: DOC,
        merge_error: "the merged document does not validate",
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <TemplateUpdatePanel
          workflowId="wf-1"
          onApplied={vi.fn()}
          onDismissed={vi.fn()}
          onClose={vi.fn()}
        />
      </AuthProvider>,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "the merged document does not validate",
    );
    expect(screen.getByTestId("workflow-update-apply")).toBeDisabled();
    expect(screen.getByTestId("workflow-update-reset")).toBeEnabled();
    expect(screen.getByTestId("workflow-update-dismiss")).toBeEnabled();
    cleanup();
  });
});


describe("build with AI panel", () => {
  it("renders the docked panel with examples, Talk, and a reviewable draft", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("POST", "/api/v1/workflows/author", () => ({
      json: {
        valid: true,
        saved: false,
        draft: DOC,
        name: "AI drafted workflow",
        trigger_event: "ticket.created",
        issues: [],
        diff: [{ op: "add", path: "nodes/end", after: DOC.nodes[0] }],
        tool_calls: [],
        usage: { prompt_tokens: 10, completion_tokens: 20, steps: 1 },
        model_info: { provider: "test", model: "scripted", resolution: "test" },
        catalogue: { version: "1", digest: "digest", node_count: 1 },
        explanation: "Leaves one internal note when a ticket arrives.",
        assumptions: ["The ticket trigger is ticket.created."],
        clarification_questions: ["Which team should see the note?"],
        setup_requirements: [{ capability: "ai_decision_surface", available: false }],
        people_channels: ["On-call team"],
        skill_version: "1",
      },
    }));
    mock.install();
    const onAccept = vi.fn();
    render(
      <AuthProvider>
        <BuildWithAiPanel
          open
          onClose={vi.fn()}
          currentDoc={null}
          subjectKind="ticket"
          triggerEvent="ticket.created"
          onAccept={onAccept}
        />
      </AuthProvider>,
    );

    expect(screen.getByTestId("workflow-ai-panel")).toBeInTheDocument();
    expect(screen.getByTestId("workflow-ai-talk")).toBeInTheDocument();
    expect(screen.getByText("Ticket created")).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: /When a new P1 ticket arrives/ }),
    );
    expect((screen.getByTestId("workflow-ai-prompt") as HTMLTextAreaElement).value).toContain(
      "When a new P1 ticket arrives",
    );
    await userEvent.click(screen.getByTestId("workflow-ai-generate"));
    await screen.findByText("Leaves one internal note when a ticket arrives.");
    expect(screen.getByText("Which team should see the note?")).toBeInTheDocument();
    expect(screen.getByText("The ticket trigger is ticket.created.")).toBeInTheDocument();
    expect(screen.getByText("Review changes (1)")).toBeInTheDocument();
    await userEvent.click(screen.getByTestId("workflow-ai-accept"));
    expect(onAccept).toHaveBeenCalledTimes(1);
    cleanup();
  });

  it("explains when on-device speech is unavailable instead of opening a remote mic", async () => {
    const original = window as unknown as Record<string, unknown>;
    const speech = original.SpeechRecognition;
    const webkit = original.webkitSpeechRecognition;
    delete original.SpeechRecognition;
    delete original.webkitSpeechRecognition;
    try {
      render(
        <AuthProvider>
          <BuildWithAiPanel
            open
            onClose={vi.fn()}
            currentDoc={null}
            subjectKind="ticket"
            triggerEvent="ticket.created"
            onAccept={vi.fn()}
          />
        </AuthProvider>,
      );
      await userEvent.click(screen.getByTestId("workflow-ai-talk"));
      expect(screen.getByTestId("workflow-ai-talk-card")).toBeInTheDocument();
      expect(screen.getByTestId("workflow-ai-talk-failure")).toHaveTextContent(
        /on-device speech recognition/i,
      );
      await userEvent.click(screen.getByRole("button", { name: "Back to typing" }));
      expect(screen.getByTestId("workflow-ai-prompt")).toBeInTheDocument();
    } finally {
      if (speech !== undefined) original.SpeechRecognition = speech;
      if (webkit !== undefined) original.webkitSpeechRecognition = webkit;
      cleanup();
    }
  });

  it("turns live speech into prompt text and discards the audio", async () => {
    const original = window as unknown as Record<string, unknown>;
    const speech = original.SpeechRecognition;
    const webkit = original.webkitSpeechRecognition;
    let instance: MockRecognition | null = null;
    class MockRecognition {
      lang = "";
      continuous = false;
      interimResults = false;
      processLocally = true;
      onresult: ((event: { resultIndex: number; results: ArrayLike<ArrayLike<{ transcript: string }> & { isFinal: boolean }> }) => void) | null = null;
      onerror: ((event: { error?: string }) => void) | null = null;
      onend: (() => void) | null = null;
      start = vi.fn();
      stop = vi.fn(() => {
        this.onend?.();
      });
      abort = vi.fn();
      constructor() {
        instance = this;
      }
    }
    (MockRecognition.prototype as unknown as { processLocally: boolean }).processLocally = true;
    original.SpeechRecognition = MockRecognition;
    try {
      render(
        <AuthProvider>
          <BuildWithAiPanel
            open
            onClose={vi.fn()}
            currentDoc={null}
            subjectKind="ticket"
            triggerEvent="ticket.created"
            onAccept={vi.fn()}
          />
        </AuthProvider>,
      );
      await userEvent.click(screen.getByTestId("workflow-ai-talk"));
      await waitFor(() => expect(instance).not.toBeNull());
      const finalResult = Object.assign(
        [{ transcript: "When a ticket is created, notify the team." }],
        { isFinal: true },
      );
      instance!.onresult?.({ resultIndex: 0, results: [finalResult] });
      await userEvent.click(screen.getByTestId("workflow-ai-stop"));
      await waitFor(() => {
        expect((screen.getByTestId("workflow-ai-prompt") as HTMLTextAreaElement).value).toContain(
          "When a ticket is created, notify the team.",
        );
      });
    } finally {
      if (speech === undefined) delete original.SpeechRecognition;
      else original.SpeechRecognition = speech;
      if (webkit === undefined) delete original.webkitSpeechRecognition;
      else original.webkitSpeechRecognition = webkit;
      cleanup();
    }
  });
});
