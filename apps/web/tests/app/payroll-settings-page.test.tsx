// Integration tests: /settings/payroll — permission gating, connection
// creation with write-only credentials, searchable mappings, period preview
// with excluded counts and unmapped warnings, held vs failed vs ready run
// actions, stub API submission, paged/filtered history, and typed transport
// failure recovery.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import PayrollSettingsPage from "../../app/settings/payroll/page";
import { AuthProvider } from "../../lib/api";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/settings/payroll",
}));

const OWNER_ME = {
  ...ME_FIXTURE,
  permissions: ["payroll:read", "payroll:manage"],
};
const MEMBER_ME = {
  ...ME_FIXTURE,
  permissions: ["tickets:view"],
};
const CONN_ID = "90000000-0000-4000-8000-000000000001";
const STUB_CONN_ID = "90000000-0000-4000-8000-000000000002";
const RUN_ID = "91000000-0000-4000-8000-000000000001";

const PROVIDERS = {
  providers: [
    {
      key: "generic_csv",
      display_name: "Generic CSV file",
      handoff_mode: "file_artifact",
      supports_connection_test: true,
      supports_mapping_validation: true,
      supports_status_reconciliation: false,
      supports_worker_refresh: false,
      secret_fields: [],
    },
    {
      key: "stub_api",
      display_name: "Stub API (test provider)",
      handoff_mode: "api_submission",
      supports_connection_test: true,
      supports_mapping_validation: true,
      supports_status_reconciliation: true,
      supports_worker_refresh: false,
      secret_fields: ["api_key"],
    },
  ],
};

function connection(over: Record<string, unknown> = {}) {
  return {
    id: CONN_ID,
    provider_key: "generic_csv",
    provider_name: "Generic CSV file",
    label: "Generic CSV",
    base_url: "https://payroll.example.test",
    settings: {},
    secrets_set: [],
    secrets_unreadable: false,
    mapping_version: 2,
    worker_mapping_count: 1,
    pay_code_mapping_count: 1,
    run_count: 1,
    status: "unconfigured",
    status_detail: null,
    last_tested_at: null,
    created_at: "2026-12-29T10:00:00Z",
    updated_at: "2026-12-29T10:00:00Z",
    ...over,
  };
}

function dataset(over: Record<string, unknown> = {}) {
  return {
    schema_version: 1,
    period_from: "2026-03-01",
    period_to: "2026-03-07",
    timezone: "UTC",
    period_start_utc: "2026-03-01T00:00:00Z",
    period_end_utc: "2026-03-08T00:00:00Z",
    entries: [
      {
        entry_id: "92000000-0000-4000-8000-000000000001",
        user_id: "93000000-0000-4000-8000-000000000001",
        display_name: "Ada Lovelace",
        email: "ada@example.test",
        work_date: "2026-03-02",
        started_at: "2026-03-02T09:00:00Z",
        minutes: 60,
        billable: true,
        work_type: "remote",
        category_label: "Remote",
        pay_code_key: "remote",
        notes: null,
        reference: "T-1",
      },
    ],
    excluded_counts: {
      draft: { entries: 1, minutes: 15 },
      submitted: { entries: 1, minutes: 10 },
      rejected: { entries: 1, minutes: 20 },
    },
    worker_totals: [
      {
        user_id: "93000000-0000-4000-8000-000000000001",
        display_name: "Ada Lovelace",
        minutes: 60,
        entries: 1,
      },
    ],
    pay_code_totals: [{ pay_code_key: "remote", minutes: 60, entries: 1 }],
    total_minutes: 60,
    total_entries: 1,
    ...over,
  };
}

function preview(over: Record<string, unknown> = {}) {
  return {
    connection_id: CONN_ID,
    provider_key: "generic_csv",
    mapping_version: 2,
    dataset: dataset(),
    unmapped: { unmapped_workers: [], unmapped_pay_codes: [] },
    ...over,
  };
}

function runDetail(over: Record<string, unknown> = {}) {
  return {
    id: RUN_ID,
    connection_id: CONN_ID,
    connection_label: "Generic CSV",
    provider_key: "generic_csv",
    period_from: "2026-03-01",
    period_to: "2026-03-07",
    timezone: "UTC",
    status: "ready",
    run_version: 1,
    total_minutes: 60,
    total_entries: 1,
    total_workers: 1,
    content_hash: "a".repeat(64),
    artifact_filename: "payroll-2026-03-01-to-2026-03-07.csv",
    provider_reference: null,
    error_code: null,
    error_detail: null,
    retry_of_run_id: null,
    previous_run_id: null,
    created_at: "2026-12-29T10:00:00Z",
    updated_at: "2026-12-29T10:00:00Z",
    submitted_at: null,
    has_artifact: true,
    mapping_version: 2,
    dataset: dataset(),
    mappings: { mapping_version: 2, workers: [], pay_codes: [] },
    refusal: null,
    diff: null,
    mutation: { seq: 1, version: 1, idempotency_key: "k" },
    ...over,
  };
}

function runSummary(over: Record<string, unknown> = {}) {
  const { mutation: _m, has_artifact: _h, artifact_filename: _a, dataset: _d, mappings: _m2, refusal: _r, diff: _df, mapping_version: _mv, ...summary } =
    runDetail();
  return { ...summary, ...over };
}

const HEALTH = {
  mapping_version: 2,
  unmapped_workers: [
    { user_id: "93000000-0000-4000-8000-000000000002", display_name: "Bob Builder", email: "bob@example.test" },
  ],
  unmapped_pay_codes: [
    { key: "non_billable", label: "Non-billable", standard: true },
  ],
  pay_code_options: [
    { key: "unclassified", label: "Unclassified (no work type)", standard: true },
    { key: "non_billable", label: "Non-billable", standard: true },
    { key: "remote", label: "Remote", standard: false },
  ],
};

let mock: MockApi;

beforeEach(() => {
  cleanup();
  window.localStorage.clear();
  seedAuthTokens();
});

function renderPage() {
  render(
    <AuthProvider>
      <PayrollSettingsPage />
    </AuthProvider>,
  );
}

function baseRoutes(me: typeof OWNER_ME, connections = [connection()]) {
  mock = new MockApi();
  mock
    .on("GET", "/api/v1/me", () => ({ json: me }))
    .on("GET", "/api/v1/org/payroll/providers", () => ({ json: PROVIDERS }))
    .on("GET", "/api/v1/org/payroll/connections", () => ({ json: connections }))
    .on("GET", `/api/v1/org/payroll/connections/${CONN_ID}/mappings/health`, () => ({ json: HEALTH }))
    .on("GET", `/api/v1/org/payroll/connections/${CONN_ID}/worker-mappings`, () => ({
      json: {
        mapping_version: 2,
        mappings: [
          {
            user_id: "93000000-0000-4000-8000-000000000001",
            display_name: "Ada Lovelace",
            email: "ada@example.test",
            provider_worker_id: "EMP-1",
            provider_display_name: null,
            provider_status: null,
            updated_at: "2026-12-29T10:00:00Z",
          },
        ],
      },
    }))
    .on("GET", `/api/v1/org/payroll/connections/${CONN_ID}/pay-code-mappings`, () => ({
      json: {
        mapping_version: 2,
        mappings: [
          {
            source_key: "remote",
            provider_pay_code: "PAY-REMOTE",
            provider_label: null,
            updated_at: "2026-12-29T10:00:00Z",
          },
        ],
      },
    }))
    .on("GET", "/api/v1/org/payroll/runs", () => ({
      json: { runs: [], total: 0, limit: 10, offset: 0 },
    }))
    .install();
}

describe("/settings/payroll", () => {
  it("non-permitted member: honest not-available state, no controls, no payroll fetches", async () => {
    baseRoutes(MEMBER_ME as typeof OWNER_ME);
    renderPage();
    expect(await screen.findByTestId("settings-not-available")).toHaveTextContent(
      /payroll export is limited to roles granted the payroll:read permission/i,
    );
    expect(screen.queryByTestId("payroll-connection-create")).toBeNull();
    expect(mock.callsTo("GET", "/api/v1/org/payroll/connections")).toHaveLength(0);
    expect(screen.getByTestId("payroll-boundary-note")).toBeDefined();
  });

  it("owner: creates a connection with a write-only credential and sees only presence", async () => {
    const connections: ReturnType<typeof connection>[] = [];
    baseRoutes(OWNER_ME, connections);
    mock.on("POST", "/api/v1/org/payroll/connections", ({ body }) => {
      const parsed = body as Record<string, unknown>;
      const created = connection({
        id: STUB_CONN_ID,
        provider_key: "stub_api",
        provider_name: "Stub API (test provider)",
        label: String(parsed.label),
        secrets_set: ["api_key"],
      });
      connections.push(created);
      return { json: created };
    });
    renderPage();
    expect(await screen.findByTestId("payroll-connections-empty")).toBeDefined();
    fireEvent.change(await screen.findByTestId("payroll-new-provider"), {
      target: { value: "stub_api" },
    });
    fireEvent.change(screen.getByTestId("payroll-new-label"), {
      target: { value: "Stub Payroll" },
    });
    fireEvent.change(screen.getByTestId("payroll-new-secret-api_key"), {
      target: { value: "sk-secret-value" },
    });
    fireEvent.click(screen.getByTestId("payroll-connection-create"));
    expect(
      await screen.findByTestId(`payroll-connection-${STUB_CONN_ID}`),
    ).toHaveTextContent("credentials set: api_key");
    const body = mock.lastBody<Record<string, unknown>>(
      "POST",
      "/api/v1/org/payroll/connections",
    );
    expect(body.secrets).toEqual({ api_key: "sk-secret-value" });
    expect(screen.getByTestId("payroll-settings-page")).not.toHaveTextContent(
      "sk-secret-value",
    );
    expect(
      (screen.getByTestId("payroll-new-secret-api_key") as HTMLInputElement).value,
    ).toBe("");
  });

  it("mappings: search filters workers and save shows a clear saved state", async () => {
    baseRoutes(OWNER_ME);
    mock.on("GET", `/api/v1/org/payroll/connections/${CONN_ID}/mappings/health`, () => ({
      json: {
        ...HEALTH,
        pay_types: [{ code: "regular", label: "Regular hours", column: "Regular Hours" }],
      },
    }));
    mock.on(
      "PUT",
      `/api/v1/org/payroll/connections/${CONN_ID}/worker-mappings/93000000-0000-4000-8000-000000000002`,
      () => ({
        json: {
          mapping_version: 3,
          mapping: {
            user_id: "93000000-0000-4000-8000-000000000002",
            display_name: "Bob Builder",
            email: "bob@example.test",
            provider_worker_id: "EMP-2",
            provider_display_name: null,
            provider_status: null,
            updated_at: "2026-12-29T10:01:00Z",
          },
        },
      }),
    );
    mock.on(
      "PUT",
      `/api/v1/org/payroll/connections/${CONN_ID}/pay-code-mappings/non_billable`,
      () => ({
        json: {
          mapping_version: 4,
          mapping: {
            source_key: "non_billable",
            provider_pay_code: "PAY-NB",
            provider_label: null,
            updated_at: "2026-12-29T10:02:00Z",
          },
        },
      }),
    );
    renderPage();
    expect(await screen.findByTestId("payroll-worker-search")).toBeDefined();
    expect(await screen.findByTestId("payroll-worker-row-93000000-0000-4000-8000-000000000001")).toBeDefined();
    fireEvent.change(screen.getByTestId("payroll-worker-search"), {
      target: { value: "bob" },
    });
    expect(screen.queryByTestId("payroll-worker-row-93000000-0000-4000-8000-000000000001")).toBeNull();
    const bobId = "93000000-0000-4000-8000-000000000002";
    fireEvent.change(await screen.findByTestId(`payroll-worker-input-${bobId}`), {
      target: { value: "EMP-2" },
    });
    fireEvent.click(screen.getByTestId(`payroll-worker-save-${bobId}`));
    expect(await screen.findByTestId(`payroll-worker-saved-${bobId}`)).toHaveTextContent("Saved.");
    expect(screen.getByLabelText("Provider pay code for Non-billable")).toBeDefined();
    fireEvent.change(screen.getByTestId("payroll-paycode-input-non_billable"), {
      target: { value: "regular" },
    });
    fireEvent.click(screen.getByTestId("payroll-paycode-save-non_billable"));
    expect(await screen.findByTestId("payroll-paycode-saved-non_billable")).toHaveTextContent("Saved.");
  });

  it("preview shows included/excluded counts and unmapped warnings; generating shows held as a distinct state with Review + Re-check", async () => {
    baseRoutes(OWNER_ME);
    mock.on("GET", "/api/v1/org/payroll/preview", () => ({
      json: preview({
        unmapped: {
          unmapped_workers: [
            {
              user_id: "93000000-0000-4000-8000-000000000002",
              display_name: "Bob Builder",
              email: "bob@example.test",
              entry_ids: ["e1"],
              minutes: 30,
            },
          ],
          unmapped_pay_codes: [
            { source_key: "non_billable", entry_ids: ["e1"], minutes: 30 },
          ],
        },
      }),
    }));
    const heldRun = runDetail({
      status: "held",
      error_code: "mapping_incomplete",
      error_detail: "held: 1 unmapped worker(s)",
      has_artifact: false,
      content_hash: null,
      artifact_filename: null,
      refusal: {
        unmapped_workers: [
          {
            user_id: "93000000-0000-4000-8000-000000000002",
            display_name: "Bob Builder",
            email: "bob@example.test",
            entry_ids: ["e1"],
            minutes: 30,
          },
        ],
        unmapped_pay_codes: [
          { source_key: "non_billable", entry_ids: ["e1"], minutes: 30 },
        ],
      },
    });
    mock.on("POST", "/api/v1/org/payroll/runs", () => ({ json: heldRun }));
    mock.on("POST", `/api/v1/org/payroll/runs/${RUN_ID}/retry`, () => ({
      json: runDetail({ id: "91000000-0000-4000-8000-000000000002", run_version: 2, retry_of_run_id: RUN_ID }),
    }));
    renderPage();
    await screen.findByTestId("payroll-connection-list");
    await screen.findByTestId("payroll-preview-button");
    fireEvent.change(screen.getByTestId("payroll-period-from"), { target: { value: "2026-03-01" } });
    fireEvent.change(screen.getByTestId("payroll-period-to"), { target: { value: "2026-03-07" } });
    fireEvent.click(screen.getByTestId("payroll-preview-button"));
    expect(await screen.findByTestId("payroll-preview-totals")).toHaveTextContent(
      "1 approved entry(ies) · 1h (60 minutes)",
    );
    expect(screen.getByTestId("payroll-preview-excluded")).toHaveTextContent("Draft excluded: 1 (15m)");
    expect(screen.getByTestId("payroll-preview-excluded")).toHaveTextContent("Submitted excluded: 1 (10m)");
    expect(screen.getByTestId("payroll-preview-excluded")).toHaveTextContent("Rejected excluded: 1 (20m)");
    expect(screen.getByTestId("payroll-preview-unmapped")).toHaveTextContent("Unmapped worker: Bob Builder");
    expect(screen.getByTestId("payroll-preview-unmapped")).toHaveTextContent("non_billable");

    fireEvent.click(screen.getByTestId("payroll-generate-button"));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Held");
    expect(screen.getByTestId("payroll-run-refusal")).toHaveTextContent("nothing was sent");
    expect(screen.getByTestId("payroll-run-review-mappings")).toBeDefined();
    expect(screen.getByTestId("payroll-run-retry")).toHaveTextContent("Re-check mappings");
    expect(screen.queryByTestId("payroll-run-submit")).toBeNull();
    expect(screen.queryByTestId("payroll-run-download")).toBeNull();

    fireEvent.click(screen.getByTestId("payroll-run-retry"));
    await waitFor(() =>
      expect(screen.getByTestId("payroll-run-version")).toHaveTextContent("v2"),
    );
    expect(screen.getByTestId("payroll-run-download")).toBeDefined();
  });

  it("API provider: explicit Submit records a provider reference; file provider shows Download", async () => {
    const stubConn = connection({
      id: STUB_CONN_ID,
      provider_key: "stub_api",
      provider_name: "Stub API (test provider)",
      label: "Stub API",
      secrets_set: ["api_key"],
      run_count: 0,
    });
    baseRoutes(OWNER_ME, [connection(), stubConn]);
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/mappings/health`, () => ({
      json: { mapping_version: 0, unmapped_workers: [], unmapped_pay_codes: [], pay_code_options: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/worker-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/pay-code-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    mock.on("POST", "/api/v1/org/payroll/runs", () => ({
      json: runDetail({
        connection_id: STUB_CONN_ID,
        connection_label: "Stub API",
        provider_key: "stub_api",
      }),
    }));
    mock.on("POST", `/api/v1/org/payroll/runs/${RUN_ID}/submit`, () => ({
      json: runDetail({
        connection_id: STUB_CONN_ID,
        connection_label: "Stub API",
        provider_key: "stub_api",
        status: "succeeded",
        provider_reference: "stub-abc123",
      }),
    }));
    renderPage();
    await screen.findByTestId("payroll-connection-list");
    await screen.findByTestId("payroll-export-connection");
    fireEvent.change(screen.getByTestId("payroll-export-connection"), {
      target: { value: STUB_CONN_ID },
    });
    fireEvent.change(screen.getByTestId("payroll-period-from"), { target: { value: "2026-03-01" } });
    fireEvent.change(screen.getByTestId("payroll-period-to"), { target: { value: "2026-03-07" } });
    fireEvent.click(screen.getByTestId("payroll-generate-button"));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Ready");
    expect(screen.getByTestId("payroll-run-submit")).toBeDefined();
    expect(screen.getByTestId("payroll-run-result")).toHaveTextContent(
      "Nothing leaves the building until you press Submit to provider.",
    );
    fireEvent.click(screen.getByTestId("payroll-run-submit"));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Succeeded");
    expect(screen.getByTestId("payroll-run-provider-reference")).toHaveTextContent(
      "stub-abc123",
    );
    expect(screen.getByTestId("payroll-run-dataset")).toHaveTextContent("Ada Lovelace");
    expect(screen.getByTestId("payroll-run-mappings")).toHaveTextContent(
      "No worker mappings in this snapshot.",
    );
    expect(mock.callsTo("POST", `/api/v1/org/payroll/runs/${RUN_ID}/submit`)).toHaveLength(1);
  });

  it("unknown provider handoff disables submit and keeps the generated file downloadable", async () => {
    const gustoConn = connection({
      id: STUB_CONN_ID,
      provider_key: "gusto",
      provider_name: "Gusto",
      label: "Gusto",
      secrets_set: [],
      run_count: 0,
    });
    baseRoutes(OWNER_ME, [connection(), gustoConn]);
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/mappings/health`, () => ({
      json: { mapping_version: 0, unmapped_workers: [], unmapped_pay_codes: [], pay_code_options: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/worker-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/pay-code-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    mock.on("POST", "/api/v1/org/payroll/runs", () => ({
      json: runDetail({
        connection_id: STUB_CONN_ID,
        connection_label: "Gusto",
        provider_key: "gusto",
      }),
    }));
    renderPage();
    await screen.findByTestId("payroll-connection-list");
    await screen.findByTestId("payroll-export-connection");
    fireEvent.change(screen.getByTestId("payroll-export-connection"), {
      target: { value: STUB_CONN_ID },
    });
    fireEvent.change(screen.getByTestId("payroll-period-from"), { target: { value: "2026-03-01" } });
    fireEvent.change(screen.getByTestId("payroll-period-to"), { target: { value: "2026-03-07" } });
    fireEvent.click(screen.getByRole("button", { name: "Generate export run" }));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Ready");
    expect(screen.queryByRole("button", { name: "Submit to provider" })).toBeNull();
    expect(
      screen.getByRole("button", { name: "Download payroll-2026-03-01-to-2026-03-07.csv" }),
    ).toBeDefined();
    expect(screen.getByTestId("payroll-run-result")).toHaveTextContent(
      "Provider handoff details are unavailable, so submission is disabled.",
    );
  });

  it("uncertain submit refreshes the run and history while keeping the error", async () => {
    const stubConn = connection({
      id: STUB_CONN_ID,
      provider_key: "stub_api",
      provider_name: "Stub API (test provider)",
      label: "Stub API",
      secrets_set: ["api_key"],
      run_count: 0,
    });
    baseRoutes(OWNER_ME, [connection(), stubConn]);
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/mappings/health`, () => ({
      json: { mapping_version: 0, unmapped_workers: [], unmapped_pay_codes: [], pay_code_options: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/worker-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/pay-code-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    const ready = runDetail({
      connection_id: STUB_CONN_ID,
      connection_label: "Stub API",
      provider_key: "stub_api",
    });
    const submitted = runDetail({
      connection_id: STUB_CONN_ID,
      connection_label: "Stub API",
      provider_key: "stub_api",
      status: "submitted",
      error_code: "network_failed",
      error_detail: "provider did not answer",
      has_artifact: false,
    });
    mock.on("POST", "/api/v1/org/payroll/runs", () => ({ json: ready }));
    mock.on("POST", `/api/v1/org/payroll/runs/${RUN_ID}/submit`, () => ({
      status: 503,
      json: { error: { message: "payroll submission outcome is unknown (network_failed)" } },
    }));
    mock.on("GET", `/api/v1/org/payroll/runs/${RUN_ID}`, () => ({ json: submitted }));
    renderPage();
    await screen.findByTestId("payroll-connection-list");
    await screen.findByTestId("payroll-export-connection");
    fireEvent.change(screen.getByTestId("payroll-export-connection"), {
      target: { value: STUB_CONN_ID },
    });
    fireEvent.change(screen.getByTestId("payroll-period-from"), { target: { value: "2026-03-01" } });
    fireEvent.change(screen.getByTestId("payroll-period-to"), { target: { value: "2026-03-07" } });
    fireEvent.click(screen.getByTestId("payroll-generate-button"));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Ready");
    const historyBefore = mock.callsTo("GET", "/api/v1/org/payroll/runs").length;
    fireEvent.click(screen.getByTestId("payroll-run-submit"));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Submitted");
    expect(await screen.findByTestId("payroll-run-error-code")).toHaveTextContent("network_failed");
    expect(screen.getByTestId("payroll-run-error")).toHaveTextContent(
      "payroll submission outcome is unknown (network_failed)",
    );
    expect(screen.getByTestId("payroll-run-submit")).toBeDefined();
    expect(mock.callsTo("GET", `/api/v1/org/payroll/runs/${RUN_ID}`)).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/org/payroll/runs").length).toBeGreaterThan(historyBefore);
  });

  it("keeps a newer history selection when an uncertain submit recovery resolves late", async () => {
    const stubConn = connection({
      id: STUB_CONN_ID,
      provider_key: "stub_api",
      provider_name: "Stub API (test provider)",
      label: "Stub API",
      secrets_set: ["api_key"],
      run_count: 0,
    });
    baseRoutes(OWNER_ME, [connection(), stubConn]);
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/mappings/health`, () => ({
      json: { mapping_version: 0, unmapped_workers: [], unmapped_pay_codes: [], pay_code_options: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/worker-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/pay-code-mappings`, () => ({
      json: { mapping_version: 0, mappings: [] },
    }));
    const ready = runDetail({
      connection_id: STUB_CONN_ID,
      connection_label: "Stub API",
      provider_key: "stub_api",
    });
    const submitted = runDetail({
      connection_id: STUB_CONN_ID,
      connection_label: "Stub API",
      provider_key: "stub_api",
      status: "submitted",
      error_code: "network_failed",
      error_detail: "provider did not answer",
      has_artifact: false,
    });
    const runBId = "91000000-0000-4000-8000-000000000002";
    const runB = runDetail({
      id: runBId,
      connection_id: STUB_CONN_ID,
      connection_label: "Run B",
      provider_key: "stub_api",
      status: "succeeded",
      provider_reference: "stub-run-b",
    });
    const runBSummary = runSummary({
      id: runBId,
      connection_id: STUB_CONN_ID,
      connection_label: "Run B",
      provider_key: "stub_api",
      status: "succeeded",
      provider_reference: "stub-run-b",
    });
    let releaseRecovery: () => void = () => {};
    const recoveryGate = new Promise<void>((resolve) => {
      releaseRecovery = resolve;
    });
    let markRecoveryReturned: () => void = () => {};
    const recoveryReturned = new Promise<void>((resolve) => {
      markRecoveryReturned = resolve;
    });
    mock.on("POST", "/api/v1/org/payroll/runs", () => ({ json: ready }));
    mock.on("POST", `/api/v1/org/payroll/runs/${RUN_ID}/submit`, () => ({
      status: 503,
      json: { error: { message: "payroll submission outcome is unknown (network_failed)" } },
    }));
    mock.on("GET", `/api/v1/org/payroll/runs/${RUN_ID}`, async () => {
      await recoveryGate;
      markRecoveryReturned();
      return { json: submitted };
    });
    mock.on("GET", "/api/v1/org/payroll/runs", () => ({
      json: { runs: [runBSummary, runSummary()], total: 2, limit: 50, offset: 0 },
    }));
    mock.on("GET", `/api/v1/org/payroll/runs/${runBId}`, () => ({ json: runB }));

    renderPage();
    await screen.findByTestId("payroll-connection-list");
    await screen.findByTestId("payroll-export-connection");
    fireEvent.change(screen.getByTestId("payroll-export-connection"), {
      target: { value: STUB_CONN_ID },
    });
    fireEvent.change(screen.getByTestId("payroll-period-from"), { target: { value: "2026-03-01" } });
    fireEvent.change(screen.getByTestId("payroll-period-to"), { target: { value: "2026-03-07" } });
    fireEvent.click(screen.getByTestId("payroll-generate-button"));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Ready");

    fireEvent.click(screen.getByTestId("payroll-run-submit"));
    await waitFor(() =>
      expect(mock.callsTo("GET", `/api/v1/org/payroll/runs/${RUN_ID}`)).toHaveLength(1),
    );
    fireEvent.click(await screen.findByTestId(`payroll-history-view-${runBId}`));
    expect(await screen.findByTestId("payroll-run-status")).toHaveTextContent("Succeeded");
    expect(screen.getByTestId("payroll-run-provider-reference")).toHaveTextContent("stub-run-b");

    releaseRecovery();
    await recoveryReturned;
    await waitFor(() =>
      expect(screen.getByTestId("payroll-run-provider-reference")).toHaveTextContent("stub-run-b"),
    );
    expect(screen.getByTestId("payroll-run-status")).toHaveTextContent("Succeeded");
    expect(screen.queryByTestId("payroll-run-error")).toBeNull();
  });

  it("replaces and clears write-only credentials without echoing the value", async () => {
    const stubConn = connection({
      id: STUB_CONN_ID,
      provider_key: "stub_api",
      provider_name: "Stub API (test provider)",
      label: "Stub API",
      secrets_set: ["api_key"],
      run_count: 0,
    });
    let secretsSet: string[] = ["api_key"];
    baseRoutes(OWNER_ME, [stubConn]);
    mock.on("PATCH", `/api/v1/org/payroll/connections/${STUB_CONN_ID}`, ({ body }) => {
      const parsed = body as Record<string, unknown>;
      if (parsed.clear_secrets === true) secretsSet = [];
      if (parsed.secrets !== undefined) secretsSet = ["api_key"];
      return { json: { ...stubConn, secrets_set: secretsSet } };
    });
    renderPage();
    await screen.findByTestId(`payroll-connection-${STUB_CONN_ID}`);
    fireEvent.click(screen.getByTestId(`payroll-connection-replace-${STUB_CONN_ID}`));
    fireEvent.change(screen.getByTestId(`payroll-edit-secret-${STUB_CONN_ID}-api_key`), {
      target: { value: "sk-replacement-secret" },
    });
    fireEvent.click(screen.getByTestId(`payroll-edit-save-${STUB_CONN_ID}`));
    await waitFor(() =>
      expect(mock.callsTo("PATCH", `/api/v1/org/payroll/connections/${STUB_CONN_ID}`)).toHaveLength(1),
    );
    expect(
      mock.lastBody<Record<string, unknown>>(
        "PATCH",
        `/api/v1/org/payroll/connections/${STUB_CONN_ID}`,
      ).secrets,
    ).toEqual({ api_key: "sk-replacement-secret" });
    expect(screen.getByTestId("payroll-settings-page")).not.toHaveTextContent(
      "sk-replacement-secret",
    );
    expect(await screen.findByTestId("payroll-action-notice")).toHaveTextContent(
      "Updated credentials",
    );

    fireEvent.click(screen.getByTestId(`payroll-connection-replace-${STUB_CONN_ID}`));
    fireEvent.click(screen.getByTestId(`payroll-connection-clear-${STUB_CONN_ID}`));
    await waitFor(() =>
      expect(mock.callsTo("PATCH", `/api/v1/org/payroll/connections/${STUB_CONN_ID}`)).toHaveLength(2),
    );
    expect(
      mock.lastBody<Record<string, unknown>>(
        "PATCH",
        `/api/v1/org/payroll/connections/${STUB_CONN_ID}`,
      ).clear_secrets,
    ).toBe(true);
    expect(await screen.findByTestId("payroll-action-notice")).toHaveTextContent(
      "Removed stored credentials",
    );
  });

  it("clears the previous connection's mappings and ignores a late response after switching", async () => {
    const stubConn = connection({
      id: STUB_CONN_ID,
      provider_key: "stub_api",
      provider_name: "Stub API (test provider)",
      label: "Stub API",
      secrets_set: ["api_key"],
      run_count: 0,
    });
    baseRoutes(OWNER_ME, [connection(), stubConn]);
    let releaseStub: () => void = () => {};
    const stubGate = new Promise<void>((resolve) => {
      releaseStub = resolve;
    });
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/mappings/health`, async () => {
      await stubGate;
      return {
        json: {
          mapping_version: 9,
          unmapped_workers: [],
          unmapped_pay_codes: [],
          pay_code_options: [{ key: "stub_only", label: "Stub only", standard: false }],
        },
      };
    });
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/worker-mappings`, async () => {
      await stubGate;
      return { json: { mapping_version: 9, mappings: [] } };
    });
    mock.on("GET", `/api/v1/org/payroll/connections/${STUB_CONN_ID}/pay-code-mappings`, async () => {
      await stubGate;
      return { json: { mapping_version: 9, mappings: [] } };
    });
    renderPage();
    await screen.findByTestId("payroll-worker-row-93000000-0000-4000-8000-000000000001");

    fireEvent.change(screen.getByTestId("payroll-mapping-connection"), {
      target: { value: STUB_CONN_ID },
    });
    // Old connection's rows disappear while the new load is pending.
    await waitFor(() =>
      expect(
        screen.queryByTestId("payroll-worker-row-93000000-0000-4000-8000-000000000001"),
      ).toBeNull(),
    );
    // Switch back before the slow stub response lands.
    fireEvent.change(screen.getByTestId("payroll-mapping-connection"), {
      target: { value: CONN_ID },
    });
    await screen.findByTestId("payroll-worker-row-93000000-0000-4000-8000-000000000001");
    releaseStub();
    await waitFor(() =>
      expect(screen.getByTestId("payroll-mapping-health")).toHaveTextContent("Mapping version 2"),
    );
    expect(screen.getByTestId("payroll-mapping-health")).not.toHaveTextContent("Stub only");
    expect(
      screen.queryByTestId("payroll-paycode-row-stub_only"),
    ).toBeNull();
  });

  it("history: failed rows offer a distinct retry action, filters and paging hit the API, transport errors recover", async () => {
    baseRoutes(OWNER_ME);
    const failed = runSummary({
      id: "91000000-0000-4000-8000-000000000009",
      status: "failed",
      error_code: "provider_unavailable",
      error_detail: "stub provider is temporarily unavailable",
      content_hash: null,
    });
    mock.on("GET", "/api/v1/org/payroll/runs", ({ query }) => {
      if (query.status === "failed") {
        return { json: { runs: [failed], total: 1, limit: 10, offset: 0 } };
      }
      if (query.offset === "10") {
        return {
          json: {
            runs: [runSummary({ id: "91000000-0000-4000-8000-000000000010" })],
            total: 12,
            limit: 10,
            offset: 10,
          },
        };
      }
      if (query.status === "held") {
        return { status: 500, json: { error: { message: "history backend exploded" } } };
      }
      const rows = Array.from({ length: 10 }, (_, i) =>
        runSummary({ id: `91000000-0000-4000-8000-00000000010${i}` }),
      );
      return { json: { runs: rows, total: 12, limit: 10, offset: 0 } };
    });
    mock.on(
      "POST",
      `/api/v1/org/payroll/runs/${failed.id}/retry`,
      () => ({
        json: runDetail({ id: "91000000-0000-4000-8000-000000000011", run_version: 2 }),
      }),
    );
    renderPage();
    expect(await screen.findByTestId("payroll-history-range")).toHaveTextContent("1–10 of 12");
    expect(screen.queryByTestId(`payroll-history-retry-${failed.id}`)).toBeNull();
    fireEvent.click(screen.getByTestId("payroll-history-next"));
    expect(await screen.findByTestId("payroll-history-range")).toHaveTextContent("11–11 of 12");

    // Status filter triggers a typed failure state with Try again, not a dead page.
    fireEvent.change(screen.getByTestId("payroll-history-status"), {
      target: { value: "held" },
    });
    expect(await screen.findByTestId("payroll-history-error")).toHaveTextContent(
      "history backend exploded",
    );
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
    // Switching to failed shows the retry action on the row.
    fireEvent.change(screen.getByTestId("payroll-history-status"), {
      target: { value: "failed" },
    });
    expect(await screen.findByTestId(`payroll-history-errorcode-${failed.id}`)).toHaveTextContent(
      "provider_unavailable",
    );
    expect(screen.getByTestId(`payroll-history-retry-${failed.id}`)).toHaveTextContent("Retry");
  });

  it("provider settings: renders declared fields, clears drafts on provider switch, and keeps input on validation errors", async () => {
    baseRoutes(OWNER_ME, []);
    mock.on("GET", "/api/v1/org/payroll/providers", () => ({
      json: {
        providers: [
          ...PROVIDERS.providers,
          {
            key: "adp",
            display_name: "ADP Workforce Now (Paydata file)",
            handoff_mode: "file_artifact",
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: false,
            supports_worker_refresh: false,
            secret_fields: [],
            settings_fields: [
              {
                key: "company_code",
                label: "Company code",
                hint: "3-character ADP company code.",
                required: true,
                default: null,
                format: "alphanumeric",
                min_len: 3,
                max_len: 3,
                uppercase: true,
              },
              {
                key: "batch_id",
                label: "Batch ID",
                hint: "Optional 1-6 character batch identifier.",
                required: false,
                default: null,
                format: "alphanumeric",
                min_len: 1,
                max_len: 6,
                uppercase: true,
              },
              {
                key: "pay_number",
                label: "Pay number",
                hint: "Optional payroll pay number.",
                required: false,
                default: "1",
                format: "digits",
                min_len: 1,
                max_len: 2,
                uppercase: false,
              },
            ],
          },
        ],
      },
    }));
    let failCreate = true;
    mock.on("POST", "/api/v1/org/payroll/connections", () => {
      if (failCreate) {
        return { status: 422, json: { error: { message: "company_code must be 3 characters" } } };
      }
      return {
        json: connection({
          id: STUB_CONN_ID,
          provider_key: "adp",
          provider_name: "ADP Workforce Now (Paydata file)",
          label: "ADP",
          settings: { company_code: "AB1", pay_number: "1" },
        }),
      };
    });
    renderPage();
    await screen.findByTestId("payroll-connections-empty");
    fireEvent.change(await screen.findByTestId("payroll-new-provider"), {
      target: { value: "adp" },
    });
    expect((screen.getByTestId("payroll-new-setting-pay_number") as HTMLInputElement).value).toBe(
      "1",
    );
    fireEvent.change(screen.getByTestId("payroll-new-setting-company_code"), {
      target: { value: "AB1" },
    });
    fireEvent.change(screen.getByTestId("payroll-new-label"), {
      target: { value: "ADP" },
    });
    fireEvent.click(screen.getByTestId("payroll-connection-create"));
    expect(await screen.findByTestId("payroll-action-error")).toHaveTextContent(
      "company_code must be 3 characters",
    );
    expect((screen.getByTestId("payroll-new-setting-company_code") as HTMLInputElement).value).toBe(
      "AB1",
    );
    failCreate = false;
    fireEvent.click(screen.getByTestId("payroll-connection-create"));
    await waitFor(() =>
      expect(mock.callsTo("POST", "/api/v1/org/payroll/connections")).toHaveLength(2),
    );
    expect(mock.lastBody<Record<string, unknown>>("POST", "/api/v1/org/payroll/connections").settings).toEqual({
      company_code: "AB1",
      pay_number: "1",
    });

    // Switching away clears the draft; switching back restores defaults only.
    fireEvent.change(screen.getByTestId("payroll-new-setting-company_code"), {
      target: { value: "ZZ9" },
    });
    fireEvent.change(screen.getByTestId("payroll-new-provider"), {
      target: { value: "generic_csv" },
    });
    expect(screen.queryByTestId("payroll-new-setting-company_code")).toBeNull();
    fireEvent.change(screen.getByTestId("payroll-new-provider"), {
      target: { value: "adp" },
    });
    expect((screen.getByTestId("payroll-new-setting-company_code") as HTMLInputElement).value).toBe(
      "",
    );
  });

  it("provider settings: edit keeps the operator's value when validation fails and saves on success", async () => {
    const adpConn = connection({
      id: STUB_CONN_ID,
      provider_key: "adp",
      provider_name: "ADP Workforce Now (Paydata file)",
      label: "ADP",
      settings: { company_code: "AB1", batch_id: "B1", pay_number: "1" },
      run_count: 0,
    });
    baseRoutes(OWNER_ME, [adpConn]);
    mock.on("GET", "/api/v1/org/payroll/providers", () => ({
      json: {
        providers: [
          ...PROVIDERS.providers,
          {
            key: "adp",
            display_name: "ADP Workforce Now (Paydata file)",
            handoff_mode: "file_artifact",
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: false,
            supports_worker_refresh: false,
            secret_fields: [],
            settings_fields: [
              {
                key: "company_code",
                label: "Company code",
                hint: "3-character ADP company code.",
                required: true,
                default: null,
                format: "alphanumeric",
                min_len: 3,
                max_len: 3,
                uppercase: true,
              },
              {
                key: "batch_id",
                label: "Batch ID",
                hint: "Optional 1-6 character batch identifier.",
                required: false,
                default: null,
                format: "alphanumeric",
                min_len: 1,
                max_len: 6,
                uppercase: true,
              },
              {
                key: "pay_number",
                label: "Pay number",
                hint: "Optional payroll pay number.",
                required: false,
                default: "1",
                format: "digits",
                min_len: 1,
                max_len: 2,
                uppercase: false,
              },
            ],
          },
        ],
      },
    }));
    let failPatch = true;
    mock.on("PATCH", `/api/v1/org/payroll/connections/${STUB_CONN_ID}`, () => {
      if (failPatch) {
        return { status: 422, json: { error: { message: "company_code must be 3 characters" } } };
      }
      return {
        json: { ...adpConn, settings: { company_code: "ZZ9", batch_id: "B2", pay_number: "2" } },
      };
    });
    renderPage();
    await screen.findByTestId(`payroll-connection-${STUB_CONN_ID}`);
    fireEvent.click(screen.getByTestId(`payroll-connection-settings-edit-${STUB_CONN_ID}`));
    const input = screen.getByTestId(
      `payroll-edit-setting-${STUB_CONN_ID}-company_code`,
    ) as HTMLInputElement;
    expect(input.value).toBe("AB1");
    fireEvent.change(input, { target: { value: "ZZ9" } });
    fireEvent.change(screen.getByTestId(`payroll-edit-setting-${STUB_CONN_ID}-batch_id`), {
      target: { value: "B2" },
    });
    fireEvent.change(screen.getByTestId(`payroll-edit-setting-${STUB_CONN_ID}-pay_number`), {
      target: { value: "2" },
    });
    fireEvent.click(screen.getByTestId(`payroll-edit-settings-save-${STUB_CONN_ID}`));
    expect(await screen.findByTestId(`payroll-edit-settings-error-${STUB_CONN_ID}`)).toHaveTextContent(
      "company_code must be 3 characters",
    );
    expect(input.value).toBe("ZZ9");
    // Editing a field clears the previous save error while keeping the draft.
    fireEvent.change(input, { target: { value: "Z9" } });
    expect(screen.queryByTestId(`payroll-edit-settings-error-${STUB_CONN_ID}`)).toBeNull();
    fireEvent.change(input, { target: { value: "ZZ9" } });
    expect(input.value).toBe("ZZ9");
    failPatch = false;
    fireEvent.click(screen.getByTestId(`payroll-edit-settings-save-${STUB_CONN_ID}`));
    await waitFor(() =>
      expect(mock.callsTo("PATCH", `/api/v1/org/payroll/connections/${STUB_CONN_ID}`)).toHaveLength(2),
    );
    expect(mock.lastBody<Record<string, unknown>>("PATCH", `/api/v1/org/payroll/connections/${STUB_CONN_ID}`).settings).toEqual({
      company_code: "ZZ9",
      batch_id: "B2",
      pay_number: "2",
    });
    expect(await screen.findByTestId("payroll-action-notice")).toHaveTextContent("Updated settings");
  });
});
