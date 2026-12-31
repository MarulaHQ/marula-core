// Offboarding default workflow record panels (issue 411): the same shipped
// template starts for a staff user and a client portal contact, collecting
// the optional reassignment and portal email inputs before the manual run.
import { beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import { RecordWorkflowPanel } from "../../components/workflow-studio/record-workflow-panel";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

const OFFBOARDING_INPUTS = [
  {
    key: "reassign_to_user_id",
    label: "Reassign open work to",
    type: "user",
    required: false,
    description: "Optional active staff user who receives open tickets and project tasks.",
  },
  {
    key: "portal_user_email",
    label: "Portal user email",
    type: "text",
    required: false,
    description: "For a client subject: email of the portal user to disable.",
  },
];

function offboardingWorkflow(subjectKind: "user" | "client") {
  return {
    id: subjectKind === "user" ? "wf-offboard-staff" : "wf-offboard-client",
    name: "Offboarding",
    trigger_event: "trigger.manual",
    subject_kind: subjectKind,
    trigger_filter: {},
    execution_mode: "deterministic",
    uses_ai: false,
    ai_nodes: [],
    inputs: OFFBOARDING_INPUTS,
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("offboarding workflow record panel", () => {
  it("starts a staff offboarding with the optional reassignment input", async () => {
    const mock = new MockApi();
    const workflow = offboardingWorkflow("user");
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({ json: { workflows: [workflow] } }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [], overdue_count: 0 },
    }));
    mock.on("POST", `/api/v1/workflows/documents/${workflow.id}/run`, () => ({
      json: { workflow_id: workflow.id, status: "queued" },
    }));
    mock.install();

    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="user" subjectId="user-42" />
      </AuthProvider>,
    );
    await screen.findByText("Offboarding");
    expect(screen.getByText("Deterministic")).toBeInTheDocument();
    expect(mock.callsTo("GET", "/api/v1/workflows/applicable")[0]?.query).toMatchObject({
      subject_kind: "user",
      subject_id: "user-42",
    });

    // Offboarding declares optional inputs, so Run now opens the form instead
    // of starting without the reassignment target.
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    expect(screen.getByLabelText(/Reassign open work to/)).toBeInTheDocument();
    expect(screen.getByLabelText(/Portal user email/)).toBeInTheDocument();
    expect(mock.callsTo("POST", `/api/v1/workflows/documents/${workflow.id}/run`)).toHaveLength(0);

    fireEvent.change(screen.getByLabelText(/Reassign open work to/), {
      target: { value: "00000000-0000-4000-8000-000000000099" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));

    await waitFor(() => {
      expect(mock.callsTo("POST", `/api/v1/workflows/documents/${workflow.id}/run`)).toHaveLength(1);
    });
    const body = mock.lastBody<{ subject_kind: string; subject_id: string; inputs: Record<string, unknown> }>(
      "POST",
      `/api/v1/workflows/documents/${workflow.id}/run`,
    );
    expect(body).toMatchObject({
      subject_kind: "user",
      subject_id: "user-42",
      inputs: { reassign_to_user_id: "00000000-0000-4000-8000-000000000099" },
    });
    expect(body.inputs).not.toHaveProperty("portal_user_email");
    cleanup();
  });

  it("starts a client portal offboarding with the portal email input", async () => {
    const mock = new MockApi();
    const workflow = offboardingWorkflow("client");
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({ json: { workflows: [workflow] } }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: {
        tasks: [
          {
            id: "task-1",
            run_id: "run-1",
            title: "Final portal offboarding review",
            status: "open",
            overdue: false,
          },
        ],
        overdue_count: 0,
      },
    }));
    mock.on("POST", `/api/v1/workflows/documents/${workflow.id}/run`, () => ({
      json: { workflow_id: workflow.id, status: "queued" },
    }));
    mock.install();

    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="client" subjectId="client-7" />
      </AuthProvider>,
    );
    await screen.findByText("Offboarding");
    expect(screen.getByText("Final portal offboarding review")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    fireEvent.change(screen.getByLabelText(/Portal user email/), {
      target: { value: "contact@acme.test" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));

    await waitFor(() => {
      expect(mock.callsTo("POST", `/api/v1/workflows/documents/${workflow.id}/run`)).toHaveLength(1);
    });
    const body = mock.lastBody<{ subject_kind: string; subject_id: string; inputs: Record<string, unknown> }>(
      "POST",
      `/api/v1/workflows/documents/${workflow.id}/run`,
    );
    expect(body).toMatchObject({
      subject_kind: "client",
      subject_id: "client-7",
      inputs: { portal_user_email: "contact@acme.test" },
    });
    expect(body.inputs).not.toHaveProperty("reassign_to_user_id");
    cleanup();
  });

  it("keeps the optional input and lets the operator retry after a rejected start", async () => {
    const mock = new MockApi();
    const workflow = offboardingWorkflow("user");
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/applicable", () => ({ json: { workflows: [workflow] } }));
    mock.on("GET", "/api/v1/workflow-tasks", () => ({
      json: { tasks: [], overdue_count: 0 },
    }));
    let attempts = 0;
    mock.on("POST", `/api/v1/workflows/documents/${workflow.id}/run`, () => {
      attempts += 1;
      if (attempts === 1) {
        return {
          status: 422,
          json: {
            error: {
              code: 422,
              reason: "validation_failed",
              message: "Reassignment target is not active",
            },
          },
        };
      }
      return { json: { workflow_id: workflow.id, status: "queued" } };
    });
    mock.install();

    render(
      <AuthProvider>
        <RecordWorkflowPanel subjectKind="user" subjectId="user-42" />
      </AuthProvider>,
    );
    await screen.findByText("Offboarding");
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    const reassign = screen.getByLabelText(/Reassign open work to/);
    fireEvent.change(reassign, {
      target: { value: "00000000-0000-4000-8000-000000000099" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));

    expect(await screen.findByText("Reassignment target is not active")).toBeInTheDocument();
    expect(reassign).toHaveValue("00000000-0000-4000-8000-000000000099");
    expect(screen.getByRole("button", { name: "Start run" })).toBeEnabled();

    fireEvent.click(screen.getByRole("button", { name: "Start run" }));
    await waitFor(() => {
      expect(mock.callsTo("POST", `/api/v1/workflows/documents/${workflow.id}/run`)).toHaveLength(2);
    });
    const body = mock.lastBody<{ inputs: Record<string, unknown> }>(
      "POST",
      `/api/v1/workflows/documents/${workflow.id}/run`,
    );
    expect(body.inputs).toMatchObject({
      reassign_to_user_id: "00000000-0000-4000-8000-000000000099",
    });
    cleanup();
  });
});
