// Ticket triage & routing template (issue 413): the deterministic template in the
// gallery, its preview metadata, and the ticket record Workflows & tasks panel
// that surfaces it for manual starts and lists the first-response task.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import WorkflowTemplatesPage from "../../app/automations/templates/page";
import { RecordWorkflowPanel } from "../../components/workflow-studio/record-workflow-panel";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/automations/templates",
}));

const TRIAGE_INPUTS = [
  { key: "type_id", label: "Ticket type", type: "text", required: false, description: "Optional ticket type UUID." },
  { key: "category_id", label: "Ticket category", type: "text", required: false, description: "Optional ticket category UUID." },
  { key: "tag", label: "Tag", type: "text", required: false, description: "Optional tag name." },
  { key: "priority", label: "Priority", type: "select", required: false, options: ["p1", "p2", "p3", "p4"] },
  { key: "sla_policy_id", label: "SLA policy", type: "text", required: false, description: "Optional SLA policy UUID." },
  { key: "board_id", label: "Target board", type: "text", required: false, description: "Optional board UUID." },
  { key: "status", label: "Status", type: "text", required: false, description: "Optional status name." },
  { key: "assignee_id", label: "Assignee", type: "user", required: false, description: "Optional staff user." },
  { key: "needs_follow_up", label: "Create a follow-up task", type: "boolean", required: false, default: false },
];

const TRIAGE_STEPS = [
  "Classify the ticket: apply the submitted ticket type, category and tag through validated ticket writes when provided.",
  "Set priority and SLA: set the submitted priority and apply the chosen or default SLA policy.",
  "Route the ticket: move it to the chosen board and status, or transition status on its current board, and assign the chosen staff user.",
  "Record the first response: a checklist task asks a person to reply to the client, and the workflow verifies a real staff-authored response exists before linking it.",
  "Optional follow-up: when requested, create a task for missing information and transition the ticket to the waiting status the person records.",
];

function triageTemplate(overrides: Record<string, unknown> = {}) {
  return {
    key: "ticket-triage",
    version: 1,
    name: "Ticket triage & routing",
    description:
      "Classifies, prioritises, SLA-binds and routes a ticket from the inputs supplied, then verifies a real first response.",
    category: "tickets",
    tags: ["default", "ticket", "triage", "routing"],
    subject_kind: "ticket",
    trigger_kind: "event",
    trigger_event: "ticket.created",
    execution_mode: "deterministic",
    ai_requirements: [],
    deterministic_fallback: null,
    required_setup: [],
    inputs: TRIAGE_INPUTS,
    steps: TRIAGE_STEPS,
    version_notes: "Initial deterministic ticket triage and routing workflow.",
    install_by_default: true,
    external_side_effects: true,
    document: {
      version: "1",
      loop_max_depth: 1,
      execution_mode: "deterministic",
      subject_kinds: ["ticket"],
      duplicate_policy: "refuse_active",
      inputs: TRIAGE_INPUTS,
      nodes: [
        { id: "record_response", node_type: "human.task", params: { title: "Record the first response" } },
        { id: "verify_response", node_type: "ticket.verifyFirstResponse", params: {} },
        { id: "stop", node_type: "flow.stop", params: {} },
      ],
      edges: [
        { from: "record_response", to: "verify_response" },
        { from: "verify_response", to: "stop" },
      ],
    },
    installed: [
      {
        workflow_id: "wf-triage",
        name: "Ticket triage & routing",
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

function recordPanelTask() {
  return {
    id: "task-1",
    run_id: "run-1",
    rule_id: "wf-triage",
    node_id: "record_response",
    title: "Record the first response",
    instructions: "Reply to the client through the ticket's own path, then complete this task.",
    assignee_kind: "any",
    assignee_user_id: null,
    assignee_role: "*",
    subject_kind: "ticket",
    subject_id: "ticket-9",
    client_id: null,
    status: "open",
    overdue: false,
    due_at: null,
    expires_at: "2027-01-03T00:00:00Z",
    form: [
      { key: "first_response_channel", label: "How did you reply?", type: "select", required: true, options: ["ticket_comment", "email"] },
    ],
    checklist: ["Reply to the client from the ticket's existing comment or email path."],
    evidence: { requireNote: true, minAttachments: 0 },
    created_at: "2026-12-31T00:00:00Z",
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

afterEach(() => {
  cleanup();
});

describe("Ticket triage & routing template gallery", () => {
  it("shows the deterministic template and previews its steps and duplicate policy", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/templates", () => ({
      json: {
        templates: [triageTemplate()],
        catalogue_digest: "triage-digest-1234",
        capabilities: {},
      },
    }));
    mock.install();

    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("Ticket triage & routing");
    expect(screen.getAllByText("Deterministic").length).toBeGreaterThan(0);
    expect(screen.getByTestId("template-card-ticket-triage")).toHaveTextContent("Tickets");

    fireEvent.click(screen.getByTestId("template-preview-ticket-triage"));
    const dialog = await screen.findByTestId("template-preview-dialog");
    expect(within(dialog).getByText("Deterministic")).toBeInTheDocument();
    expect(dialog).toHaveTextContent("Ticket created");
    expect(dialog).toHaveTextContent("Record the first response");
    expect(dialog).not.toHaveTextContent("AI needs:");
    expect(dialog).toHaveTextContent('"duplicate_policy": "refuse_active"');

    fireEvent.click(within(dialog).getByRole("button", { name: "Use template" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/templates/ticket-triage/use").length).toBe(1);
    });
  });
});

describe("Ticket triage & routing on the ticket record panel", () => {
  it("lists the triage workflow and first-response task, and starts a manual run", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-triage",
            name: "Ticket triage & routing",
            trigger_event: "trigger.manual",
            subject_kind: "ticket",
            trigger_filter: {},
            execution_mode: "deterministic",
            uses_ai: false,
            ai_nodes: [],
            inputs: TRIAGE_INPUTS,
          },
        ],
      },
    }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [recordPanelTask()], overdue_count: 0 },
    }));
    mock.on("POST", "/api/v1/workflows/documents/wf-triage/run", () => ({
      json: { workflow_id: "wf-triage", status: "queued" },
    }));
    mock.install();

    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="ticket" subjectId="ticket-9" />
      </AuthProvider>,
    );
    await screen.findByText("Ticket triage & routing");
    const panel = screen.getByRole("region", { name: "Workflows and tasks" });
    expect(within(panel).getByText("Deterministic")).toBeInTheDocument();
    expect(within(panel).getByText("Record the first response")).toBeInTheDocument();
    expect(within(panel).getByRole("link", { name: "Open My tasks" })).toHaveAttribute(
      "href",
      "/automations/tasks",
    );

    fireEvent.click(within(panel).getByRole("button", { name: "Run now" }));
    fireEvent.click(within(panel).getByRole("button", { name: "Start run" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-triage/run").length).toBe(1);
    });
    expect(mock.lastBody("POST", "/api/v1/workflows/documents/wf-triage/run")).toMatchObject({
      subject_kind: "ticket",
      subject_id: "ticket-9",
    });
  });

  it("surfaces the event-triggered workflow on the ticket without starting it", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-triage-event",
            name: "Ticket triage & routing",
            trigger_event: "ticket.created",
            subject_kind: "ticket",
            trigger_filter: {},
            execution_mode: "deterministic",
            uses_ai: false,
            ai_nodes: [],
            inputs: TRIAGE_INPUTS,
          },
        ],
      },
    }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [], overdue_count: 0 },
    }));
    mock.on("POST", "/api/v1/workflows/documents/wf-triage-event/run", () => ({
      json: { workflow_id: "wf-triage-event", status: "queued" },
    }));
    mock.install();

    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="ticket" subjectId="ticket-9" />
      </AuthProvider>,
    );
    await screen.findByText("Ticket triage & routing");
    const panel = screen.getByRole("region", { name: "Workflows and tasks" });
    expect(within(panel).getByText("ticket.created")).toBeInTheDocument();
    expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-triage-event/run").length).toBe(0);
  });
});
