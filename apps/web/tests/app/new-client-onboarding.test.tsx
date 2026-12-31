// Web regression coverage for the new-client onboarding default workflow
// (issue 409): the template gallery presents it as a deterministic seeded default
// for clients, and the existing client-record Workflow panel starts it for an
// existing client without asking for new-client inputs.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import WorkflowTemplatesPage from "../../app/automations/templates/page";
import { RecordWorkflowPanel } from "../../components/workflow-studio/record-workflow-panel";
import type { WorkflowDocumentDoc } from "../../lib/workflow-canvas/document";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/automations/templates",
}));

const DOC: WorkflowDocumentDoc = {
  version: "1",
  nodes: [
    { id: "client_record_task", node_type: "human.task", params: {} },
    { id: "stop", node_type: "flow.stop", params: {} },
  ],
  edges: [{ from: "client_record_task", to: "stop" }],
  loop_max_depth: 1,
};

const INPUTS = [
  { key: "new_client_name", label: "New client name", type: "text", required: false },
  { key: "primary_contact_email", label: "Primary contact email", type: "text", required: false },
  { key: "site_name", label: "Primary site name", type: "text", required: false },
  { key: "account_manager", label: "Account manager", type: "user", required: false },
  { key: "start_date", label: "Onboarding due date", type: "date", required: false },
  {
    key: "send_welcome_email",
    label: "Send welcome email",
    type: "boolean",
    required: false,
    default: true,
  },
];

function onboardingTemplate() {
  return {
    key: "new-client-onboarding",
    version: 1,
    name: "New-client onboarding",
    description:
      "A checklist-driven onboarding workflow for a client with six assigned human steps.",
    category: "onboarding",
    tags: ["default", "onboarding", "client", "checklist"],
    subject_kind: "client",
    trigger_kind: "manual",
    trigger_event: "trigger.manual",
    execution_mode: "deterministic",
    ai_requirements: [],
    deterministic_fallback: null,
    required_setup: [],
    inputs: INPUTS,
    steps: [
      "Create the client through the normal path when new-client details are supplied",
      "Confirm the client record and billing contact details with an evidence note",
      "Prepare portal access through the portal invitation flow",
    ],
    version_notes: "Initial deterministic new-client onboarding template.",
    install_by_default: true,
    external_side_effects: true,
    document: DOC,
    installed: [
      {
        workflow_id: "wf-onboard",
        name: "New-client onboarding",
        enabled: false,
        lifecycle_state: "paused",
        installed_version: 1,
        latest_version: 1,
        update_available: false,
      },
    ],
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("new-client onboarding template", () => {
  it("renders as a seeded deterministic client template with a readable preview", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/templates", () => ({
      json: {
        templates: [onboardingTemplate()],
        catalogue_digest: "digest-onboarding-1234",
        capabilities: {},
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("New-client onboarding");
    const card = screen.getByTestId("template-card-new-client-onboarding");
    expect(card).toHaveTextContent("Deterministic");
    expect(card).toHaveTextContent("Default");
    expect(card).toHaveTextContent("Clients");
    expect(card).toHaveTextContent("Run manually from a record");
    expect(card).toHaveTextContent("New-client onboarding (paused)");

    fireEvent.click(screen.getByTestId("template-preview-new-client-onboarding"));
    const dialog = await screen.findByTestId("template-preview-dialog");
    expect(dialog).toHaveTextContent("Deterministic");
    expect(dialog).toHaveTextContent("Confirm the client record and billing contact details");
    cleanup();
  });

  it("starts the workflow for an existing client from the client record panel", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-onboard",
            name: "New-client onboarding",
            trigger_event: "trigger.manual",
            subject_kind: "client",
            trigger_filter: {},
            execution_mode: "deterministic",
            uses_ai: false,
            ai_nodes: [],
            inputs: INPUTS,
          },
        ],
      },
    }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: {
        tasks: [
          {
            id: "task-1",
            run_id: "run-1",
            parent_run_id: null,
            rule_id: "wf-onboard",
            node_id: "portal_task",
            iteration: 0,
            title: "Prepare portal access",
            instructions: "Invite the agreed contacts.",
            assignee_kind: "starter",
            assignee_user_id: null,
            assignee_role: null,
            subject_kind: "client",
            subject_id: "client-42",
            client_id: "client-42",
            status: "open",
            overdue: false,
            due_at: null,
            expires_at: "2027-01-07T00:00:00Z",
            form: [],
            checklist: [],
            evidence: {},
            completed_at: null,
            completed_by: null,
            note: null,
            fields: {},
            files: [],
            waiver_reason: null,
            created_at: "2026-12-31T00:00:00Z",
            updated_at: "2026-12-31T00:00:00Z",
          },
        ],
        overdue_count: 0,
      },
    }));
    mock.on("POST", "/api/v1/workflows/documents/wf-onboard/run", () => ({
      json: { workflow_id: "wf-onboard", status: "queued" },
    }));
    mock.install();
    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="client" subjectId="client-42" />
      </AuthProvider>,
    );
    await screen.findByText("New-client onboarding");
    expect(screen.getByText("Prepare portal access")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run now" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-onboard/run").length).toBe(1);
    });
    const body = mock.lastBody("POST", "/api/v1/workflows/documents/wf-onboard/run") as Record<
      string,
      unknown
    >;
    expect(body).toMatchObject({
      subject_kind: "client",
      subject_id: "client-42",
    });
    expect(body.inputs).toBeUndefined();
    await screen.findByRole("button", { name: "Started" });
    cleanup();
  });
});
