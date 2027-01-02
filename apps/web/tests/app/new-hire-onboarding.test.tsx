// Web regression coverage for the new-hire onboarding default workflow
// (issue 412): the template gallery presents it as a deterministic default for
// users, the Team start form submits the typed start inputs with an
// idempotency key and surfaces the one-time invite link, and a duplicate
// email refusal keeps the form recoverable.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import WorkflowTemplatesPage from "../../app/automations/templates/page";
import { NewHireStartPanel } from "../../components/workflow-studio/new-hire-start-panel";
import { RecordWorkflowPanel } from "../../components/workflow-studio/record-workflow-panel";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/automations/templates",
}));

const INPUTS = [
  {
    key: "employee_name",
    label: "New hire name",
    type: "text",
    required: false,
    description: "Name shown on the new Marula account and invitation.",
  },
  {
    key: "employee_email",
    label: "Work email",
    type: "text",
    required: false,
    description: "Work email for the invitation.",
  },
  {
    key: "role",
    label: "Primary role",
    type: "text",
    required: false,
    description: "Builtin org role preset assigned at invite.",
  },
  { key: "additional_roles", label: "Additional roles", type: "long_text", required: false },
  { key: "start_date", label: "Start date", type: "date", required: false },
  { key: "manager_user_id", label: "Manager or owner", type: "user", required: false },
  { key: "equipment_notes", label: "Equipment notes", type: "long_text", required: false },
  { key: "licence_notes", label: "Licence notes", type: "long_text", required: false },
  {
    key: "required_training",
    label: "Required training and policies",
    type: "long_text",
    required: false,
  },
];

function newHireTemplate() {
  return {
    key: "new-hire-onboarding",
    version: 1,
    name: "New-hire onboarding",
    description:
      "Onboard a new hire with a tracked checklist: invite the Marula user inactive with validated roles.",
    category: "people",
    tags: ["default", "onboarding", "new-hire", "people"],
    subject_kind: "user",
    trigger_kind: "manual",
    trigger_event: "trigger.manual",
    execution_mode: "deterministic",
    ai_requirements: [],
    deterministic_fallback: null,
    required_setup: [],
    inputs: INPUTS,
    steps: [
      "Start action: invite the new hire through the normal inactive-user invitation path and link the user to the run.",
      "Confirm account and role: verify invite acceptance and account activation.",
      "Set up identity-provider account manually with evidence.",
      "Record required software licences with reference, owner and due date.",
      "Allocate or record equipment using existing records or manual evidence.",
      "Complete required training and policy sign-off with acknowledgement evidence.",
      "Final review by the manager or owner.",
    ],
    version_notes: "Initial deterministic new-hire onboarding template.",
    install_by_default: true,
    external_side_effects: true,
    document: {
      version: "1",
      loop_max_depth: 4,
      execution_mode: "deterministic",
      inputs: INPUTS,
      nodes: [
        { id: "invite_status", node_type: "user.onboardingStatus", params: {} },
        { id: "stop", node_type: "flow.stop", params: {} },
      ],
      edges: [{ from: "invite_status", to: "stop" }],
    },
    installed: [
      {
        workflow_id: "wf-new-hire",
        name: "New-hire onboarding",
        enabled: false,
        lifecycle_state: "paused",
        installed_version: 1,
        latest_version: 1,
        update_available: false,
      },
    ],
  };
}

function enabledWorkflowDocument() {
  const template = newHireTemplate();
  return {
    id: "wf-new-hire",
    name: "New-hire onboarding",
    enabled: true,
    trigger_event: "trigger.manual",
    revision: 1,
    subject_kind: "user",
    created_by: ME_FIXTURE.user_id,
    definition: template.document,
    template_key: "new-hire-onboarding",
    archived_at: null,
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

afterEach(() => {
  cleanup();
});

describe("new-hire onboarding workflow", () => {
  it("renders as a seeded deterministic people template with readable steps", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/templates", () => ({
      json: {
        templates: [newHireTemplate()],
        catalogue_digest: "digest-new-hire-1234",
        capabilities: {},
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("New-hire onboarding");
    const card = screen.getByTestId("template-card-new-hire-onboarding");
    expect(card).toHaveTextContent("Deterministic");
    expect(card).toHaveTextContent("Default");
    expect(card).toHaveTextContent("People");
    expect(card).toHaveTextContent("Users");
    expect(card).toHaveTextContent("Run manually from a record");

    fireEvent.click(screen.getByTestId("template-preview-new-hire-onboarding"));
    const dialog = await screen.findByTestId("template-preview-dialog");
    expect(dialog).toHaveTextContent("Confirm account and role");
    expect(dialog).toHaveTextContent("Complete required training and policy sign-off");
  });

  it("starts onboarding with typed inputs, idempotency key and the one-time invite link", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({
      json: { documents: [enabledWorkflowDocument()] },
    }));
    mock.on("POST", "/api/v1/workflows/documents/wf-new-hire/run", () => ({
      json: {
        workflow_id: "wf-new-hire",
        job_id: "job-1",
        status: "queued",
        subject_kind: "user",
        subject_id: "00000000-0000-4000-8000-000000000123",
        invite: {
          setup_token: "setup-token-123",
          expires_at: "2027-01-09T00:00:00Z",
        },
        mutation: {
          seq: 1,
          version: 1,
          updated_at: "2027-01-02T00:00:00Z",
          before: null,
          after: null,
          idempotency_key: "key",
        },
      },
    }));
    mock.install();
    const onStarted = vi.fn();
    render(
      <AuthProvider>
        <NewHireStartPanel
          members={[
            {
              id: "00000000-0000-4000-8000-000000000001",
              display_name: "Owner",
              email: "owner@marula.test",
              is_active: true,
            },
          ]}
          onStarted={onStarted}
        />
      </AuthProvider>,
    );
    const trigger = await screen.findByTestId("new-hire-start-trigger");
    fireEvent.click(trigger);

    fireEvent.change(screen.getByLabelText(/New hire name/), {
      target: { value: "Ada Newhire" },
    });
    fireEvent.change(screen.getByLabelText(/Work email/), {
      target: { value: "ada@newhire.test" },
    });
    fireEvent.change(screen.getByLabelText(/Primary role/), {
      target: { value: "technician" },
    });
    fireEvent.change(screen.getByLabelText(/Additional roles/), {
      target: { value: "senior_tech" },
    });
    fireEvent.change(screen.getByLabelText(/Start date/), {
      target: { value: "2027-02-01" },
    });
    fireEvent.change(screen.getByLabelText(/Manager or owner/), {
      target: { value: "00000000-0000-4000-8000-000000000001" },
    });
    fireEvent.change(screen.getByLabelText(/Equipment notes/), {
      target: { value: "Laptop and toolbox" },
    });
    fireEvent.change(screen.getByLabelText(/Licence notes/), {
      target: { value: "Microsoft 365 E3" },
    });
    fireEvent.change(screen.getByLabelText(/Required training and policies/), {
      target: { value: "Security policy" },
    });
    fireEvent.click(screen.getByTestId("new-hire-start-submit"));

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/documents/wf-new-hire/run")).toHaveLength(1);
    });
    const body = mock.lastBody<{
      subject_kind: string;
      inputs: Record<string, unknown>;
      idempotency_key: string;
    }>("POST", "/api/v1/workflows/documents/wf-new-hire/run");
    expect(body.subject_kind).toBe("user");
    expect(body.idempotency_key).toBeTruthy();
    expect(body.inputs).toMatchObject({
      employee_name: "Ada Newhire",
      employee_email: "ada@newhire.test",
      role: "technician",
      additional_roles: "senior_tech",
      start_date: "2027-02-01",
      manager_user_id: "00000000-0000-4000-8000-000000000001",
      equipment_notes: "Laptop and toolbox",
      licence_notes: "Microsoft 365 E3",
      required_training: "Security policy",
    });
    expect(body).not.toHaveProperty("subject_id");

    const success = await screen.findByTestId("new-hire-start-success");
    expect(success).toHaveTextContent("Started onboarding for");
    expect(
      (screen.getByLabelText(/Accept-invite link/) as HTMLInputElement).value,
    ).toContain("token=setup-token-123");
    expect(onStarted).toHaveBeenCalledWith({
      userId: "00000000-0000-4000-8000-000000000123",
      email: "ada@newhire.test",
    });
  });

  it("shows a duplicate-user refusal inside the form without clearing input", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({
      json: { documents: [enabledWorkflowDocument()] },
    }));
    mock.on("POST", "/api/v1/workflows/documents/wf-new-hire/run", () => ({
      status: 409,
      json: {
        error: {
          code: 409,
          reason: "user_email_taken",
          message: "an account with this email already exists",
        },
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <NewHireStartPanel members={[]} />
      </AuthProvider>,
    );
    fireEvent.click(await screen.findByTestId("new-hire-start-trigger"));
    fireEvent.change(screen.getByLabelText(/New hire name/), {
      target: { value: "Existing Person" },
    });
    fireEvent.change(screen.getByLabelText(/Work email/), {
      target: { value: "existing@newhire.test" },
    });
    fireEvent.click(screen.getByTestId("new-hire-start-submit"));
    expect(
      await screen.findByText("A user with this email already exists in this org."),
    ).toBeInTheDocument();
    expect(screen.getByLabelText(/Work email/)).toHaveValue("existing@newhire.test");
    expect(screen.getByTestId("new-hire-start-submit")).toBeEnabled();
  });

  it("is visible on the user record panel with its open tasks", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({
      json: {
        workflows: [
          {
            id: "wf-new-hire",
            name: "New-hire onboarding",
            trigger_event: "trigger.manual",
            subject_kind: "user",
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
            rule_id: "wf-new-hire",
            node_id: "manager_account_role_task",
            title: "Confirm account and role",
            subject_kind: "user",
            subject_id: "user-new",
            status: "open",
            overdue: false,
          },
        ],
        overdue_count: 0,
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="user" subjectId="user-new" />
      </AuthProvider>,
    );
    await screen.findByText("New-hire onboarding");
    expect(screen.getByText("Deterministic")).toBeInTheDocument();
    expect(screen.getByText("Confirm account and role")).toBeInTheDocument();
  });
});
