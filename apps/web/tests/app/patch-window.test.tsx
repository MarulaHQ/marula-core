// Patch-window preparation panel (issue 416): upcoming windows and prep
// completion, last outcome and history, notice state, schedule hydration and
// saving with typed inputs, ad-hoc manual start and error/unavailable paths.
import { beforeEach, describe, expect, it } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import { PatchWindowPanel } from "../../components/workflow-studio/patch-window-panel";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

const CLIENT_ID = "00000000-0000-4000-8000-0000000000c1";
const WORKFLOW_ID = "00000000-0000-4000-8000-0000000000a1";
const SCHEDULE_ID = "00000000-0000-4000-8000-0000000000b1";
const WINDOW_ID = "00000000-0000-4000-8000-0000000000d1";
const HISTORY_ID = "00000000-0000-4000-8000-0000000000d2";
const USER_ID = "00000000-0000-4000-8000-000000000031";

function windowRow(overrides: Record<string, unknown> = {}) {
  return {
    id: WINDOW_ID,
    workflow_id: WORKFLOW_ID,
    run_id: "00000000-0000-4000-8000-0000000000e1",
    client_id: CLIENT_ID,
    window_key: "2027-02-01T04:00",
    window_start: "2027-02-01T05:00:00Z",
    window_end: "2027-02-01T07:00:00Z",
    timezone: "America/New_York",
    lead_time_hours: 48,
    scope: "Acme HQ workstations",
    responsible_user_id: USER_ID,
    responsible_team: "Network operations",
    maintenance_note: "Change freeze ends Friday",
    status: "confirmed",
    conflicts: [],
    risks: [],
    has_conflicts: false,
    schedule_confirmed_at: "2027-01-30T12:00:00Z",
    schedule_confirmed_by: USER_ID,
    conflict_acknowledged: false,
    conflict_acknowledged_at: null,
    conflict_acknowledged_by: null,
    confirm_notes: "Window confirmed with dispatch",
    risks_reviewed_at: "2027-01-30T13:00:00Z",
    risks_reviewed_by: USER_ID,
    risk_notes: "No open risks",
    risk_links: "https://example.test/ticket/1",
    notice_state: "queued",
    notice_detail: null,
    notice_sent_at: "2027-01-30T12:05:00Z",
    notifications: [
      {
        id: "00000000-0000-4000-8000-0000000000f1",
        contact_id: "00000000-0000-4000-8000-0000000000c2",
        email: "it@acme.example",
        status: "queued",
        email_message_id: "00000000-0000-4000-8000-0000000000e2",
        detail: null,
      },
    ],
    work_project_id: "00000000-0000-4000-8000-0000000000e3",
    work_task_ids: ["00000000-0000-4000-8000-0000000000e4"],
    work_lined_up_at: "2027-01-30T14:00:00Z",
    work_lined_up_by: USER_ID,
    outcome: null,
    outcome_notes: null,
    outcome_evidence: null,
    follow_up_needed: false,
    follow_up_task_id: null,
    outcome_recorded_by: null,
    outcome_recorded_at: null,
    prep_state: {
      total: 5,
      open: 2,
      completed: 3,
      waived: 0,
      expired: 0,
      cancelled: 0,
      ready: false,
    },
    created_at: "2027-01-29T08:00:00Z",
    updated_at: "2027-01-30T14:00:00Z",
    ...overrides,
  };
}

const VIEW_BASE = {
  client_id: CLIENT_ID,
  client_name: "Acme Patch",
  upcoming: [windowRow()],
  history: [
    windowRow({
      id: HISTORY_ID,
      window_key: "2026-12-01T04:00",
      window_start: "2026-12-01T05:00:00Z",
      window_end: "2026-12-01T07:00:00Z",
      outcome: "blocked",
      outcome_notes: "Remote access was unavailable",
      outcome_evidence: "change CHG-44",
      outcome_recorded_at: "2026-12-01T12:00:00Z",
      notice_state: "held",
      notifications: [],
      notice_detail: "no_contacts",
      prep_state: { total: 5, open: 0, completed: 4, waived: 1, expired: 0, cancelled: 0, ready: true },
    }),
  ],
};
const VIEW = {
  ...VIEW_BASE,
  last_outcome: VIEW_BASE.history[0],
};

function schedule(overrides: Record<string, unknown> = {}) {
  return {
    id: SCHEDULE_ID,
    workflow_id: WORKFLOW_ID,
    name: "Patch-window prep · Acme Patch",
    cadence: "monthly",
    time_of_day: "09:00:00",
    day_of_week: null,
    day_of_month: 1,
    timezone: "America/New_York",
    scope_kind: "subject",
    scope_key: `subject:client:${CLIENT_ID}`,
    subject_kind: "client",
    subject_id: CLIENT_ID,
    inputs: {
      lead_time_hours: 48,
      duration_hours: 3,
      scope: "Acme HQ workstations",
      responsible_team: "Network operations",
      responsible_user_id: USER_ID,
      notify_contact_ids: "00000000-0000-4000-8000-0000000000c2",
      notify_emails: "it@acme.example",
      maintenance_note: "Change freeze ends Friday",
      send_notice: true,
      followup_on_incomplete: false,
    },
    enabled: true,
    next_run_at: "2027-02-01T04:00:00Z",
    last_run_at: null,
    last_error: null,
    created_by: USER_ID,
    created_at: "2027-01-01T08:00:00Z",
    updated_at: "2027-01-01T08:00:00Z",
    ...overrides,
  };
}

const DOCUMENTS = {
  documents: [
    {
      id: WORKFLOW_ID,
      name: "Patch-window prep",
      template_key: "patch-window-prep",
      lifecycle_state: "active",
      enabled: true,
      archived_at: null,
    },
  ],
};

function setupApi(options: {
  view?: unknown;
  viewStatus?: number;
  schedules?: unknown[];
  onCreate?: (body: unknown) => unknown;
  onPatch?: (body: unknown) => unknown;
} = {}): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  if (options.viewStatus && options.viewStatus >= 400) {
    mock.on("GET", `/api/v1/workflows/patch-window/clients/${CLIENT_ID}`, () => ({
      status: options.viewStatus,
      json: { error: { message: "Patch windows unavailable" } },
    }));
  } else {
    mock.on("GET", `/api/v1/workflows/patch-window/clients/${CLIENT_ID}`, () => ({
      json: options.view ?? VIEW,
    }));
  }
  mock.on("GET", "/api/v1/workflows/schedules", () => ({
    json: { schedules: options.schedules ?? [schedule()] },
  }));
  mock.on("GET", "/api/v1/workflows/documents", () => ({ json: DOCUMENTS }));
  mock.on("POST", "/api/v1/workflows/schedules", ({ body }) => ({
    json: {
      schedule: options.onCreate
        ? options.onCreate(body)
        : schedule({ id: "new-schedule", ...(body as Record<string, unknown>) }),
      mutation: { seq: 1, version: 1, updated_at: "2027-01-02T10:00:00Z", before: null, after: null },
    },
  }));
  mock.on("PATCH", `/api/v1/workflows/schedules/${SCHEDULE_ID}`, ({ body }) => ({
    json: {
      schedule: options.onPatch
        ? options.onPatch(body)
        : schedule({ ...(body as Record<string, unknown>), updated_at: "patched" }),
      mutation: { seq: 2, version: 2, updated_at: "2027-01-02T10:00:00Z", before: null, after: null },
    },
  }));
  mock.on("POST", `/api/v1/workflows/documents/${WORKFLOW_ID}/run`, () => ({
    json: { workflow_id: WORKFLOW_ID, status: "queued" },
  }));
  mock.install();
  return mock;
}

beforeEach(() => {
  seedAuthTokens();
});

describe("patch-window prep panel", () => {
  it("shows upcoming windows, prep completion, notice state, history and hydrates the schedule", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <PatchWindowPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await screen.findByTestId("patch-client-summary");

    expect(screen.getByTestId("patch-last-outcome")).toHaveTextContent("Blocked");
    const upcoming = screen.getByTestId("patch-upcoming-row");
    expect(upcoming).toHaveTextContent("2027-02-01T04:00");
    expect(upcoming).toHaveTextContent("Prep 3 of 5 complete");
    expect(upcoming).toHaveTextContent("Notice queued");
    expect(upcoming).toHaveTextContent("it@acme.example (queued)");
    expect(screen.getByTestId("patch-history-row")).toHaveTextContent("Remote access was unavailable");
    expect(screen.getByTestId("patch-history-row")).toHaveTextContent("change CHG-44");

    await waitFor(() => expect(screen.getByLabelText("Timezone")).toHaveValue("America/New_York"));
    expect(screen.getByLabelText("Cadence")).toHaveValue("monthly");
    expect(screen.getByLabelText("Lead time before window (hours)")).toHaveValue(48);
    expect(screen.getByLabelText("Window duration (hours)")).toHaveValue(3);
    expect(screen.getByLabelText("Sites or scope")).toHaveValue("Acme HQ workstations");
    expect(screen.getByLabelText("Responsible team")).toHaveValue("Network operations");
    expect(screen.getByLabelText("Responsible user ID")).toHaveValue(USER_ID);
    expect(screen.getByLabelText("Notify contact IDs")).toHaveValue(
      "00000000-0000-4000-8000-0000000000c2",
    );
    expect(screen.getByLabelText("Extra notice emails")).toHaveValue("it@acme.example");
    expect(screen.getByLabelText("Maintenance or blackout note")).toHaveValue(
      "Change freeze ends Friday",
    );
    expect(screen.getByTestId("patch-schedule-save")).toHaveTextContent("Save schedule");

    const viewCalls = mock.callsTo(
      "GET",
      `/api/v1/workflows/patch-window/clients/${CLIENT_ID}`,
    );
    expect(viewCalls).toHaveLength(1);
    const scheduleCalls = mock.callsTo("GET", "/api/v1/workflows/schedules");
    expect(scheduleCalls[0]?.query.subject_kind).toBe("client");
    expect(scheduleCalls[0]?.query.subject_id).toBe(CLIENT_ID);
  });

  it("saves schedule edits with typed inputs and validates lead time", async () => {
    let patched: Record<string, unknown> | null = null;
    setupApi({
      onPatch: (body) => {
        patched = body as Record<string, unknown>;
        return schedule({ ...(body as Record<string, unknown>), updated_at: "patched" });
      },
    });
    render(
      <AuthProvider>
        <PatchWindowPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await waitFor(() => expect(screen.getByLabelText("Lead time before window (hours)")).toHaveValue(48));

    fireEvent.change(screen.getByLabelText("Lead time before window (hours)"), {
      target: { value: "99999" },
    });
    fireEvent.click(screen.getByTestId("patch-schedule-save"));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Lead time must be a whole number of hours from 0 to 8760.",
    );
    expect(patched).toBeNull();

    fireEvent.change(screen.getByLabelText("Lead time before window (hours)"), {
      target: { value: "24" },
    });
    fireEvent.change(screen.getByLabelText("Responsible team"), {
      target: { value: `Patch team ${Date.now()}` },
    });
    fireEvent.change(screen.getByLabelText("Extra notice emails"), {
      target: { value: "ops@acme.example" },
    });
    fireEvent.click(screen.getByTestId("patch-schedule-save"));
    await screen.findByText("Schedule saved.");

    const body = patched as Record<string, unknown> | null;
    expect(body).not.toBeNull();
    expect(body).toMatchObject({
      cadence: "monthly",
      time_of_day: "09:00",
      day_of_month: 1,
      timezone: "America/New_York",
      enabled: true,
      inputs: {
        lead_time_hours: 24,
        duration_hours: 3,
        notify_emails: "ops@acme.example",
        notify_contact_ids: "00000000-0000-4000-8000-0000000000c2",
        send_notice: true,
        followup_on_incomplete: false,
      },
    });
  });

  it("starts an ad-hoc window from the client panel with the typed inputs", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <PatchWindowPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await waitFor(() => expect(screen.getByLabelText("Lead time before window (hours)")).toHaveValue(48));
    fireEvent.change(screen.getByLabelText("Window start"), {
      target: { value: "2027-03-15T09:00" },
    });
    fireEvent.change(screen.getByLabelText("Window end"), {
      target: { value: "2027-03-15T11:00" },
    });
    fireEvent.change(screen.getByLabelText("Ad-hoc scope"), {
      target: { value: "Branch office servers" },
    });
    fireEvent.click(screen.getByTestId("patch-start-button"));
    await screen.findByText("Patch-window prep started.");
    const startCall = mock.callsTo(
      "POST",
      `/api/v1/workflows/documents/${WORKFLOW_ID}/run`,
    )[0];
    expect(startCall?.body).toMatchObject({
      subject_kind: "client",
      subject_id: CLIENT_ID,
      inputs: {
        window_start: "2027-03-15T09:00",
        window_end: "2027-03-15T11:00",
        scope: "Branch office servers",
        lead_time_hours: 48,
        duration_hours: 3,
        timezone: "America/New_York",
        send_notice: true,
        followup_on_incomplete: false,
      },
    });
  });

  it("reports unavailable history without hiding the schedule form", async () => {
    setupApi({ viewStatus: 500 });
    render(
      <AuthProvider>
        <PatchWindowPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    const alerts = await screen.findAllByRole("alert");
    expect(alerts.some((alert) => alert.textContent?.includes("Patch windows unavailable"))).toBe(
      true,
    );
    expect(screen.getByLabelText("Cadence")).toBeInTheDocument();
  });
});
