// Backup verification panel (issue 414): client summary/history/follow-ups, the
// team queue of due/overdue/failing clients, schedule hydration and saving
// with typed inputs, creation when no schedule exists, and error/empty paths.
import { beforeEach, describe, expect, it } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import { BackupVerificationPanel } from "../../components/workflow-studio/backup-verification-panel";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

const CLIENT_ID = "00000000-0000-4000-8000-0000000000c1";
const OTHER_CLIENT_ID = "00000000-0000-4000-8000-0000000000c2";
const WORKFLOW_ID = "00000000-0000-4000-8000-0000000000a1";
const SCHEDULE_ID = "00000000-0000-4000-8000-0000000000b1";
const PERIOD_ID = "00000000-0000-4000-8000-0000000000d1";
const FOLLOWUP_ID = "00000000-0000-4000-8000-0000000000f1";
const TICKET_ID = "00000000-0000-4000-8000-0000000000e1";
const ASSIGNEE_ID = "00000000-0000-4000-8000-000000000031";

const PERIOD = {
  id: PERIOD_ID,
  workflow_id: WORKFLOW_ID,
  run_id: null,
  client_id: CLIENT_ID,
  period_key: "2026-11-01",
  slot: "2026-11-01T08:30:00Z",
  due_at: "2026-11-02T08:30:00Z",
  restore_due: true,
  verification_result: "pass",
  verification_notes: "Nightly backups completed for both sources",
  verification_evidence: "https://backup.example.test/jobs/42",
  verified_by: ASSIGNEE_ID,
  verified_at: "2026-11-01T09:45:00Z",
  restore_result: "pass",
  restore_notes: "Restore verified",
  restore_evidence: "restore-proof",
  restore_verified_by: ASSIGNEE_ID,
  restore_verified_at: "2026-11-01T11:00:00Z",
  created_at: "2026-11-01T08:30:00Z",
  updated_at: "2026-11-01T11:00:00Z",
};

const HISTORY = {
  client_id: CLIENT_ID,
  client_name: "Acme Backup",
  last_verification: PERIOD,
  last_restore_at: "2026-11-01T11:00:00Z",
  open_followups: 1,
  periods: [PERIOD],
  followups: [
    {
      id: FOLLOWUP_ID,
      client_id: CLIENT_ID,
      period_key: "2026-11-01",
      failure_kind: "verification_failed",
      status: "open",
      ticket_id: TICKET_ID,
      summary: "Backup job failed for mailbox store",
      resolved_at: null,
      created_at: "2026-11-01T09:45:00Z",
    },
  ],
};

const QUEUE = {
  rows: [
    {
      client_id: CLIENT_ID,
      client_name: "Acme Backup",
      period_id: PERIOD_ID,
      period_key: "2026-11-01",
      due_at: "2026-11-02T08:30:00Z",
      restore_due: true,
      verification_result: "fail",
      restore_result: "not_verified",
      state: "failing",
    },
    {
      client_id: OTHER_CLIENT_ID,
      client_name: "Overdue Client",
      period_id: "00000000-0000-4000-8000-0000000000d2",
      period_key: "2026-10-01",
      due_at: "2026-10-02T08:30:00Z",
      restore_due: false,
      verification_result: null,
      restore_result: null,
      state: "overdue",
    },
  ],
  total: 2,
};

function schedule(overrides: Record<string, unknown> = {}) {
  return {
    id: SCHEDULE_ID,
    workflow_id: WORKFLOW_ID,
    name: "Backup verification · Acme Backup",
    cadence: "daily",
    time_of_day: "08:30:00",
    day_of_week: null,
    day_of_month: null,
    timezone: "America/New_York",
    scope_kind: "subject",
    scope_key: `subject:client:${CLIENT_ID}`,
    subject_kind: "client",
    subject_id: CLIENT_ID,
    inputs: {
      responsible_team: "Network operations",
      backup_sources: "Veeam nightly + M365 mailbox",
      restore_check_every_n: 2,
      escalation_assignee_id: ASSIGNEE_ID,
    },
    enabled: true,
    next_run_at: "2026-12-31T13:30:00Z",
    last_run_at: null,
    last_error: null,
    created_by: ASSIGNEE_ID,
    created_at: "2026-11-01T08:00:00Z",
    updated_at: "2026-11-01T08:00:00Z",
    ...overrides,
  };
}

const DOCUMENTS = {
  documents: [
    {
      id: WORKFLOW_ID,
      name: "Backup verification",
      template_key: "backup-verification",
      lifecycle_state: "active",
      enabled: true,
      archived_at: null,
    },
  ],
};

function setupApi(options: {
  history?: unknown;
  historyStatus?: number;
  queue?: unknown;
  schedules?: unknown[];
  documents?: unknown;
  onCreate?: (body: unknown) => unknown;
  onPatch?: (body: unknown) => unknown;
} = {}): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  if (options.historyStatus && options.historyStatus >= 400) {
    mock.on("GET", `/api/v1/workflows/backup-verification/clients/${CLIENT_ID}`, () => ({
      status: options.historyStatus,
      json: { error: { message: "History unavailable" } },
    }));
  } else {
    mock.on("GET", `/api/v1/workflows/backup-verification/clients/${CLIENT_ID}`, () => ({
      json: options.history ?? HISTORY,
    }));
  }
  mock.on("GET", "/api/v1/workflows/backup-verification/queue", () => ({
    json: options.queue ?? QUEUE,
  }));
  mock.on("GET", "/api/v1/workflows/schedules", () => ({
    json: { schedules: options.schedules ?? [schedule()] },
  }));
  mock.on("GET", "/api/v1/workflows/documents", () => ({ json: options.documents ?? DOCUMENTS }));
  mock.on("POST", "/api/v1/workflows/schedules", ({ body }) => ({
    json: {
      schedule: options.onCreate ? options.onCreate(body) : schedule({ id: "new-schedule", updated_at: "new" }),
      mutation: { seq: 1, version: 1, updated_at: "2026-12-31T10:00:00Z", before: null, after: null },
    },
  }));
  mock.on("PATCH", `/api/v1/workflows/schedules/${SCHEDULE_ID}`, ({ body }) => ({
    json: {
      schedule: options.onPatch ? options.onPatch(body) : schedule({ updated_at: "patched" }),
      mutation: { seq: 2, version: 2, updated_at: "2026-12-31T10:00:00Z", before: null, after: null },
    },
  }));
  mock.install();
  return mock;
}

beforeEach(() => {
  seedAuthTokens();
});

describe("backup verification panel", () => {
  it("shows summary, history, follow-ups, queue and hydrates the schedule", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <BackupVerificationPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await screen.findByTestId("backup-client-summary");

    // Last verification and restore are read from the real history endpoint.
    expect(screen.getByTestId("backup-last-verification-notes")).toHaveTextContent(
      "Nightly backups completed for both sources",
    );
    expect(screen.getByTestId("backup-last-restore")).toHaveTextContent(/2026|Nov/);
    const summary = screen.getByTestId("backup-client-summary");
    expect(summary).toHaveTextContent("Pass");
    expect(summary).toHaveTextContent("Needs attention");

    // History and follow-up rows.
    expect(screen.getAllByTestId("backup-history-row")).toHaveLength(1);
    expect(screen.getByTestId("backup-history-row")).toHaveTextContent("2026-11-01");
    expect(screen.getByTestId("backup-history-row")).toHaveTextContent(
      "https://backup.example.test/jobs/42",
    );
    expect(screen.getByTestId("backup-history-row")).toHaveTextContent("Restore: Pass");
    expect(screen.getByTestId("backup-followup-row")).toHaveTextContent("verification failed");
    expect(screen.getByTestId("backup-followup-row")).toHaveTextContent("Backup job failed");

    // Team queue shows failing and overdue clients with their states.
    const queueRows = screen.getAllByTestId("backup-queue-row");
    expect(queueRows).toHaveLength(2);
    expect(queueRows[0]).toHaveAttribute("data-state", "failing");
    expect(queueRows[0]).toHaveTextContent("Acme Backup");
    expect(queueRows[0]).toHaveTextContent("Failing");
    expect(queueRows[1]).toHaveAttribute("data-state", "overdue");
    expect(queueRows[1]).toHaveTextContent("Overdue Client");
    expect(queueRows[1]).toHaveTextContent("Overdue");

    // The schedule form is hydrated from the existing schedule and inputs.
    expect(screen.getByLabelText("Cadence")).toHaveValue("daily");
    expect(screen.getByLabelText("Check time")).toHaveValue("08:30");
    await waitFor(() =>
      expect(screen.getByLabelText("Timezone")).toHaveValue("America/New_York"),
    );
    expect(screen.getByLabelText("Responsible team")).toHaveValue("Network operations");
    expect(screen.getByLabelText("Backup sources or labels")).toHaveValue(
      "Veeam nightly + M365 mailbox",
    );
    expect(screen.getByLabelText("Restore check every N periods")).toHaveValue(2);
    expect(screen.getByLabelText("Escalation assignee user ID")).toHaveValue(ASSIGNEE_ID);
    expect(screen.getByTestId("backup-schedule-save")).toHaveTextContent("Save schedule");

    // Reads came from the history, queue, schedules and documents endpoints.
    expect(
      mock.callsTo("GET", `/api/v1/workflows/backup-verification/clients/${CLIENT_ID}`),
    ).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/workflows/backup-verification/queue")).toHaveLength(1);
    const scheduleCalls = mock.callsTo("GET", "/api/v1/workflows/schedules");
    expect(scheduleCalls).toHaveLength(1);
    expect(scheduleCalls[0]?.query.subject_kind).toBe("client");
    expect(scheduleCalls[0]?.query.subject_id).toBe(CLIENT_ID);
  });

  it("saves schedule edits with typed inputs and validates the restore cadence", async () => {
    let patched: Record<string, unknown> | null = null;
    const mock = setupApi({
      schedules: [schedule()],
      onPatch: (body) => {
        patched = body as Record<string, unknown>;
        return schedule({ ...(body as Record<string, unknown>), updated_at: "patched" });
      },
    });
    render(
      <AuthProvider>
        <BackupVerificationPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await screen.findByLabelText("Restore check every N periods");
    await waitFor(() => expect(screen.getByTestId("backup-schedule-save")).toBeEnabled());
    await waitFor(() => expect(screen.getByLabelText("Timezone")).toHaveValue("America/New_York"));

    // Validation refuses a bad cadence before any request.
    fireEvent.change(screen.getByLabelText("Restore check every N periods"), {
      target: { value: "0" },
    });
    fireEvent.click(screen.getByTestId("backup-schedule-save"));
    expect(await screen.findByText(/Restore check cadence must be/)).toBeInTheDocument();
    expect(mock.callsTo("PATCH", `/api/v1/workflows/schedules/${SCHEDULE_ID}`)).toHaveLength(0);

    // Weekly schedule with changed timezone, team and cadence.
    fireEvent.change(screen.getByLabelText("Cadence"), { target: { value: "weekly" } });
    expect(screen.getByLabelText("Day of week")).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Day of week"), { target: { value: "3" } });
    fireEvent.change(screen.getByLabelText("Check time"), { target: { value: "09:15" } });
    fireEvent.change(screen.getByLabelText("Timezone"), { target: { value: "Europe/London" } });
    fireEvent.change(screen.getByLabelText("Responsible team"), {
      target: { value: "Field operations" },
    });
    fireEvent.change(screen.getByLabelText("Restore check every N periods"), {
      target: { value: "6" },
    });
    fireEvent.change(screen.getByLabelText("Escalation assignee user ID"), {
      target: { value: "00000000-0000-4000-8000-000000000099" },
    });
    fireEvent.click(screen.getByTestId("backup-schedule-save"));

    await waitFor(() => {
      expect(mock.callsTo("PATCH", `/api/v1/workflows/schedules/${SCHEDULE_ID}`)).toHaveLength(1);
    });
    expect(patched).toMatchObject({
      name: "Backup verification · Acme Backup",
      cadence: "weekly",
      time_of_day: "09:15",
      day_of_week: 3,
      day_of_month: null,
      timezone: "Europe/London",
      enabled: true,
      inputs: {
        responsible_team: "Field operations",
        backup_sources: "Veeam nightly + M365 mailbox",
        restore_check_every_n: 6,
        escalation_assignee_id: "00000000-0000-4000-8000-000000000099",
      },
    });
    expect(await screen.findByText("Schedule saved.")).toBeInTheDocument();
    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/workflows/schedules")).toHaveLength(2);
    });
  });

  it("creates a schedule when none exists and keeps the queue visible on a history error", async () => {
    let created: Record<string, unknown> | null = null;
    const initialSchedules: unknown[] = [];
    const mock = setupApi({
      historyStatus: 500,
      queue: { rows: [], total: 0 },
      schedules: initialSchedules,
      onCreate: (body) => {
        created = body as Record<string, unknown>;
        const made = schedule({
          id: "new-schedule",
          ...(body as Record<string, unknown>),
          updated_at: "new",
        });
        initialSchedules.push(made);
        return made;
      },
    });
    render(
      <AuthProvider>
        <BackupVerificationPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );

    // History failure is surfaced without hiding the queue or the form.
    expect(await screen.findByText("History unavailable")).toBeInTheDocument();
    expect(screen.getByText("No clients need attention right now.")).toBeInTheDocument();
    expect(screen.getByTestId("backup-schedule-save")).toHaveTextContent("Create schedule");
    await waitFor(() => expect(screen.getByTestId("backup-schedule-save")).toBeEnabled());
    expect(screen.getByLabelText("Timezone")).toHaveValue("UTC");
    expect(screen.getByLabelText("Restore check every N periods")).toHaveValue(4);

    fireEvent.change(screen.getByLabelText("Timezone"), { target: { value: "UTC" } });
    fireEvent.click(screen.getByTestId("backup-schedule-save"));

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/workflows/schedules")).toHaveLength(1);
    });
    expect(created).toMatchObject({
      workflow_id: WORKFLOW_ID,
      cadence: "daily",
      time_of_day: "08:30",
      day_of_week: null,
      day_of_month: null,
      timezone: "UTC",
      scope_kind: "subject",
      subject_kind: "client",
      subject_id: CLIENT_ID,
      enabled: true,
      inputs: {
        responsible_team: "operations",
        backup_sources: "Primary backup set",
        restore_check_every_n: 4,
      },
    });
    expect(await screen.findByText("Schedule saved.")).toBeInTheDocument();
  });

  it("lets the operator choose which existing schedule to edit when several exist", async () => {
    const secondWorkflowId = "00000000-0000-4000-8000-0000000000a2";
    const secondScheduleId = "00000000-0000-4000-8000-0000000000b2";
    let patchedTo: string | null = null;
    const mock = setupApi({
      documents: {
        documents: [
          ...DOCUMENTS.documents,
          {
            id: secondWorkflowId,
            name: "Backup verification second copy",
            template_key: "backup-verification",
            lifecycle_state: "active",
            enabled: true,
            archived_at: null,
          },
        ],
      },
      schedules: [
        schedule(),
        schedule({
          id: secondScheduleId,
          workflow_id: secondWorkflowId,
          name: "Second backup schedule",
          timezone: "Europe/Paris",
        }),
      ],
      onPatch: (body) => {
        patchedTo = (body as Record<string, unknown>).name as string;
        return schedule({ id: secondScheduleId, workflow_id: secondWorkflowId, ...(body as Record<string, unknown>) });
      },
    });
    mock.on("PATCH", `/api/v1/workflows/schedules/${secondScheduleId}`, ({ body }) => {
      patchedTo = (body as Record<string, unknown>).name as string;
      return {
        json: {
          schedule: schedule({
            id: secondScheduleId,
            workflow_id: secondWorkflowId,
            ...(body as Record<string, unknown>),
          }),
          mutation: { seq: 2, version: 2, updated_at: "2026-12-31T10:00:00Z", before: null, after: null },
        },
      };
    });
    render(
      <AuthProvider>
        <BackupVerificationPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    const selector = await screen.findByLabelText("Schedule to edit");
    expect(selector).toBeInTheDocument();
    fireEvent.change(selector, { target: { value: secondWorkflowId } });
    await waitFor(() =>
      expect(screen.getByLabelText("Timezone")).toHaveValue("Europe/Paris"),
    );
    fireEvent.click(screen.getByTestId("backup-schedule-save"));
    await waitFor(() => {
      expect(mock.callsTo("PATCH", `/api/v1/workflows/schedules/${secondScheduleId}`)).toHaveLength(1);
    });
    expect(patchedTo).toBe("Second backup schedule");
  });

  it("renders the team queue alone when no client is selected", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <BackupVerificationPanel />
      </AuthProvider>,
    );
    await screen.findByTestId("backup-queue-panel");
    expect(screen.getAllByTestId("backup-queue-row")).toHaveLength(2);
    expect(screen.queryByTestId("backup-client-summary")).not.toBeInTheDocument();
    expect(screen.queryByTestId("backup-schedule-panel")).not.toBeInTheDocument();
    expect(
      mock.callsTo("GET", `/api/v1/workflows/backup-verification/clients/${CLIENT_ID}`),
    ).toHaveLength(0);
    expect(mock.callsTo("GET", "/api/v1/workflows/backup-verification/queue")).toHaveLength(1);
  });
});
