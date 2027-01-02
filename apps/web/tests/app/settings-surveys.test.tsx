// Integration test: /settings/surveys edits the seeded ticket-closed-csat
// default workflow rather than a separate settings store.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import SurveysSettingsPage from "../../app/settings/surveys/page";
import { MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/settings/surveys",
}));

const inputRef = (key: string) => ({ $ref: { from: "inputs", path: key } });

const DOC = {
  id: "wf-csat",
  name: "CSAT survey on close",
  enabled: false,
  trigger_event: "ticket.closed",
  revision: 3,
  subject_kind: "ticket",
  created_by: "user-1",
  template_key: "ticket-closed-csat",
  template_version: 1,
  lifecycle_state: "paused",
  definition: {
    version: "1",
    loop_max_depth: 1,
    execution_mode: "deterministic",
    subject_kinds: ["ticket"],
    duplicate_policy: "refuse_active",
    inputs: [
      { key: "min_interval_hours", type: "number", default: 168 },
      { key: "token_ttl_days", type: "number", default: 14 },
      { key: "quiet_from", type: "long_text", default: "" },
      { key: "quiet_until", type: "long_text", default: "" },
      { key: "delay", type: "long_text", default: "" },
    ],
    nodes: [
      {
        id: "request_survey",
        node_type: "csat.request",
        params: {
          minIntervalHours: inputRef("min_interval_hours"),
          tokenTtlDays: inputRef("token_ttl_days"),
          quietFrom: inputRef("quiet_from"),
          quietUntil: inputRef("quiet_until"),
          delay: inputRef("delay"),
        },
      },
      { id: "stop", node_type: "flow.stop", params: {} },
    ],
    edges: [{ from: "request_survey", to: "stop" }],
  },
};

function setupApi() {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({
    json: {
      user_id: "user-1",
      org_id: "org-1",
      email: "owner@marula.test",
      display_name: "Owner",
      timezone: "UTC",
      permissions: ["admin:view", "admin:edit"],
      roles: ["owner"],
    },
  }));
  mock.on("GET", "/api/v1/settings/org", () => ({
    json: [{ key: "email.transport", value: "smtp" }],
  }));
  mock.on("GET", "/api/v1/settings/registry", () => ({
    json: { settings: [] },
  }));
  mock.on("GET", "/api/v1/workflows/documents", () => ({
    json: { documents: [DOC] },
  }));
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("/settings/surveys", () => {
  it("loads the CSAT default workflow and saves its inputs + enabled state", async () => {
    const mock = setupApi();
    let patchBody: unknown = null;
    mock.on("PATCH", "/api/v1/workflows/documents/wf-csat", ({ body }) => {
      patchBody = body;
      return {
        json: {
          ...DOC,
          ...(body as Record<string, unknown>),
          revision: 4,
          lifecycle_state: "active",
        },
      };
    });

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );

    await screen.findByText("Open in Workflow Studio");
    const send = screen.getByTestId("csat-send-on-resolve") as HTMLInputElement;
    expect(send.checked).toBe(false);
    expect((screen.getByTestId("csat-min-interval") as HTMLInputElement).value).toBe("168");

    fireEvent.click(send);
    fireEvent.change(screen.getByTestId("csat-min-interval"), { target: { value: "48" } });
    fireEvent.change(screen.getByTestId("csat-token-ttl"), { target: { value: "21" } });
    fireEvent.change(screen.getByTestId("csat-quiet-from"), { target: { value: "22:00" } });
    fireEvent.change(screen.getByTestId("csat-quiet-until"), { target: { value: "07:00" } });
    fireEvent.change(screen.getByTestId("csat-delay"), { target: { value: "2h" } });
    fireEvent.click(screen.getByTestId("csat-save"));

    await waitFor(() => expect(mock.callsTo("PATCH", "/api/v1/workflows/documents/wf-csat").length).toBe(1));
    expect(patchBody).toMatchObject({ enabled: true, expected_revision: 3 });
    const inputs = (patchBody as { definition: { inputs: Array<{ key: string; default: unknown }> } })
      .definition.inputs;
    const defaults = Object.fromEntries(inputs.map((i) => [i.key, i.default]));
    expect(defaults).toEqual({
      min_interval_hours: 48,
      token_ttl_days: 21,
      quiet_from: "22:00",
      quiet_until: "07:00",
      delay: "2h",
    });
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    cleanup();
  });

  it("blocks invalid survey policy values before saving", async () => {
    const mock = setupApi();
    mock.on("PATCH", "/api/v1/workflows/documents/wf-csat", () => ({
      json: { ...DOC, enabled: true, revision: 4 },
    }));

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    await screen.findByText("Open in Workflow Studio");
    fireEvent.click(screen.getByTestId("csat-send-on-resolve"));
    fireEvent.change(screen.getByTestId("csat-min-interval"), { target: { value: "" } });
    fireEvent.change(screen.getByTestId("csat-token-ttl"), { target: { value: "0" } });
    fireEvent.change(screen.getByTestId("csat-quiet-from"), { target: { value: "22:00" } });
    fireEvent.change(screen.getByTestId("csat-delay"), { target: { value: "400d" } });
    fireEvent.click(screen.getByTestId("csat-save"));

    expect(await screen.findByText(/whole number of hours/)).toBeInTheDocument();
    expect(screen.getByText(/whole number of days/)).toBeInTheDocument();
    expect(screen.getByText(/both quiet-hour bounds/)).toBeInTheDocument();
    expect(screen.getByText(/at most 365 days/)).toBeInTheDocument();
    expect(mock.callsTo("PATCH", "/api/v1/workflows/documents/wf-csat")).toHaveLength(0);
    expect(screen.getByTestId("csat-save")).toBeEnabled();
    cleanup();
  });

  it("keeps the form read-only for admin grants without admin:edit", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "settings:manage", "special:manage_plugins"],
        roles: ["custom"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({ json: { documents: [DOC] } }));
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByText("Open in Workflow Studio")).toBeInTheDocument();
    expect(screen.queryByTestId("csat-save")).not.toBeInTheDocument();
    expect(screen.getByTestId("csat-send-on-resolve")).toBeDisabled();
    expect(screen.getByTestId("csat-min-interval")).toBeDisabled();
    cleanup();
  });

  it("disables saving when the CSAT default workflow is missing", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "admin:edit"],
        roles: ["owner"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({ json: { documents: [] } }));
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    expect(
      await screen.findByText(/default workflow is not installed for this workspace/),
    ).toBeInTheDocument();
    expect(screen.getByTestId("csat-save")).toBeDisabled();
    cleanup();
  });

  it("shows a load error with retry instead of claiming the workflow is missing", async () => {
    const mock = new MockApi();
    let fail = true;
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "admin:edit"],
        roles: ["owner"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () =>
      fail
        ? { status: 503, json: { error: { message: "temporarily unavailable" } } }
        : { json: { documents: [DOC] } },
    );
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(/Could not load|temporarily/);
    expect(screen.queryByText(/not installed for this workspace/)).not.toBeInTheDocument();
    fail = false;
    fireEvent.click(screen.getByTestId("csat-retry"));
    expect(await screen.findByText("Open in Workflow Studio")).toBeInTheDocument();
    cleanup();
  });

  it("makes policy fields read-only when csat params no longer reference the seeded inputs", async () => {
    const mock = new MockApi();
    const customized = {
      ...DOC,
      definition: {
        ...DOC.definition,
        nodes: [
          {
            id: "request_survey",
            node_type: "csat.request",
            params: {
              minIntervalHours: 48,
              tokenTtlDays: 14,
              quietFrom: "",
              quietUntil: "",
              delay: "",
            },
          },
          { id: "stop", node_type: "flow.stop", params: {} },
        ],
      },
    };
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "admin:edit"],
        roles: ["owner"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({ json: { documents: [customized] } }));
    let patchBody: unknown = null;
    mock.on("PATCH", "/api/v1/workflows/documents/wf-csat", ({ body }) => {
      patchBody = body;
      return {
        json: {
          ...customized,
          ...(body as Record<string, unknown>),
          revision: 4,
          lifecycle_state: "active",
        },
      };
    });
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    await screen.findByText("Open in Workflow Studio");
    expect(screen.getByTestId("csat-customized")).toHaveTextContent(/Workflow Studio/);
    expect(screen.getByTestId("csat-min-interval")).toBeDisabled();
    expect(screen.getByTestId("csat-token-ttl")).toBeDisabled();
    expect(screen.getByTestId("csat-quiet-from")).toBeDisabled();
    expect(screen.getByTestId("csat-quiet-until")).toBeDisabled();
    expect(screen.getByTestId("csat-delay")).toBeDisabled();

    // Turning sending on still works, but preserves the stored definition.
    fireEvent.click(screen.getByTestId("csat-send-on-resolve"));
    fireEvent.click(screen.getByTestId("csat-save"));
    await waitFor(() =>
      expect(mock.callsTo("PATCH", "/api/v1/workflows/documents/wf-csat").length).toBe(1),
    );
    expect(patchBody).toEqual({ enabled: true, expected_revision: 3 });
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    cleanup();
  });

  it("makes policy fields read-only when seeded input definitions are missing", async () => {
    const mock = setupApi();
    const missing = {
      ...DOC,
      definition: {
        ...DOC.definition,
        inputs: DOC.definition.inputs.filter((input) => input.key !== "delay"),
      },
    };
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "admin:edit"],
        roles: ["owner"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({ json: { documents: [missing] } }));
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    await screen.findByText("Open in Workflow Studio");
    expect(screen.getByTestId("csat-customized")).toHaveTextContent(/Workflow Studio/);
    expect(screen.getByTestId("csat-min-interval")).toBeDisabled();
    expect(screen.getByTestId("csat-delay")).toBeDisabled();
    cleanup();
  });

  it("allows disabling an invalid survey draft while preserving the stored definition", async () => {
    const mock = new MockApi();
    const active = { ...DOC, enabled: true, lifecycle_state: "active" };
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "admin:edit"],
        roles: ["owner"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({ json: { documents: [active] } }));
    let patchBody: unknown = null;
    mock.on("PATCH", "/api/v1/workflows/documents/wf-csat", ({ body }) => {
      patchBody = body;
      return {
        json: { ...active, ...(body as Record<string, unknown>), revision: 4, lifecycle_state: "paused" },
      };
    });
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    await screen.findByText("Open in Workflow Studio");
    fireEvent.change(screen.getByTestId("csat-min-interval"), { target: { value: "" } });
    fireEvent.click(screen.getByTestId("csat-send-on-resolve"));
    fireEvent.click(screen.getByTestId("csat-save"));

    await waitFor(() =>
      expect(mock.callsTo("PATCH", "/api/v1/workflows/documents/wf-csat").length).toBe(1),
    );
    expect(patchBody).toEqual({ enabled: false, expected_revision: 3 });
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    expect((screen.getByTestId("csat-min-interval") as HTMLInputElement).value).toBe("168");
    expect(screen.getByTestId("csat-min-interval")).toBeDisabled();
    cleanup();
  });

  it("keeps the edits and allows retry after a rejected save", async () => {
    const mock = setupApi();
    let fail = true;
    mock.on("PATCH", "/api/v1/workflows/documents/wf-csat", ({ body }) => {
      if (fail) {
        return {
          status: 422,
          json: { error: { message: "the workflow owner is blocked", reason: "forbidden" } },
        };
      }
      return {
        json: { ...DOC, ...(body as Record<string, unknown>), revision: 4, lifecycle_state: "active" },
      };
    });

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    await screen.findByText("Open in Workflow Studio");
    fireEvent.click(screen.getByTestId("csat-send-on-resolve"));
    fireEvent.change(screen.getByTestId("csat-min-interval"), { target: { value: "48" } });
    fireEvent.click(screen.getByTestId("csat-save"));

    expect(await screen.findByText("the workflow owner is blocked")).toBeInTheDocument();
    expect((screen.getByTestId("csat-send-on-resolve") as HTMLInputElement).checked).toBe(true);
    expect((screen.getByTestId("csat-min-interval") as HTMLInputElement).value).toBe("48");
    const save = screen.getByTestId("csat-save") as HTMLButtonElement;
    expect(save).toBeEnabled();
    expect(save).toHaveTextContent("Save changes");

    fail = false;
    fireEvent.click(save);
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    expect(mock.callsTo("PATCH", "/api/v1/workflows/documents/wf-csat").length).toBe(2);
    cleanup();
  });

  it("omits enabled when saving policy edits without a toggle change", async () => {
    const mock = new MockApi();
    const active = { ...DOC, enabled: true, lifecycle_state: "active" };
    mock.on("GET", "/api/v1/me", () => ({
      json: {
        user_id: "user-1",
        org_id: "org-1",
        email: "owner@marula.test",
        display_name: "Owner",
        timezone: "UTC",
        permissions: ["admin:view", "admin:edit"],
        roles: ["owner"],
      },
    }));
    mock.on("GET", "/api/v1/settings/org", () => ({ json: [] }));
    mock.on("GET", "/api/v1/settings/registry", () => ({ json: { settings: [] } }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({ json: { documents: [active] } }));
    let patchBody: Record<string, unknown> | null = null;
    mock.on("PATCH", "/api/v1/workflows/documents/wf-csat", ({ body }) => {
      patchBody = body as Record<string, unknown>;
      return {
        json: { ...active, ...patchBody, revision: 4, lifecycle_state: "active" },
      };
    });
    mock.install();

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    await screen.findByText("Open in Workflow Studio");
    fireEvent.change(screen.getByTestId("csat-min-interval"), { target: { value: "48" } });
    fireEvent.click(screen.getByTestId("csat-save"));

    await waitFor(() =>
      expect(mock.callsTo("PATCH", "/api/v1/workflows/documents/wf-csat").length).toBe(1),
    );
    expect(patchBody).not.toBeNull();
    expect(patchBody).not.toHaveProperty("enabled");
    expect(patchBody).toMatchObject({ expected_revision: 3 });
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    cleanup();
  });

  it("requires an explicit choice when multiple installs share the template key", async () => {
    const mock = setupApi();
    const draft = {
      ...DOC,
      id: "wf-draft",
      name: "CSAT survey on close",
      enabled: false,
      lifecycle_state: "draft",
    };
    const active = {
      ...DOC,
      id: "wf-active",
      name: "CSAT follow-up",
      enabled: true,
      lifecycle_state: "active",
      revision: 7,
      definition: {
        ...DOC.definition,
        inputs: DOC.definition.inputs.map((input) =>
          input.key === "min_interval_hours" ? { ...input, default: 48 } : input,
        ),
      },
    };
    mock.on("GET", "/api/v1/workflows/documents", () => ({
      json: { documents: [draft, active] },
    }));

    render(
      <AuthProvider>
        <SurveysSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("csat-workflow-choose")).toHaveTextContent(/More than one/);
    expect(screen.queryByText("Open in Workflow Studio")).not.toBeInTheDocument();
    const select = screen.getByTestId("csat-workflow-select") as HTMLSelectElement;
    expect(select.value).toBe("");
    expect(screen.getByTestId("csat-send-on-resolve")).toBeDisabled();

    fireEvent.change(select, { target: { value: "wf-active" } });
    expect(await screen.findByText("Open in Workflow Studio")).toBeInTheDocument();
    expect((screen.getByTestId("csat-send-on-resolve") as HTMLInputElement).checked).toBe(true);
    expect((screen.getByTestId("csat-min-interval") as HTMLInputElement).value).toBe("48");
    cleanup();
  });
});
