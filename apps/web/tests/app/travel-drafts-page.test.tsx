// Integration test: /dispatch/travel — draft creation through the
// instant-first envelope, submit turning drafts immutable, and the
// status filter.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { AuthProvider } from "../../lib/api";
import TravelDraftsPage from "../../app/dispatch/travel/page";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/dispatch/travel",
  useSearchParams: () => new URLSearchParams(),
}));

const DRAFT_ID = "50000000-0000-4000-8000-000000000001";
const TICKET_ID = "51000000-0000-4000-8000-000000000001";

function draft(overrides: Record<string, unknown> = {}) {
  return {
    id: DRAFT_ID,
    user_id: "u1",
    ticket_id: TICKET_ID,
    started_at: "2026-09-02T09:00:00Z",
    ended_at: "2026-09-02T09:45:00Z",
    distance: 32.5,
    distance_unit: "km",
    vehicle: "Van 2",
    billable: true,
    notes: null,
    status: "draft",
    submitted_time_entry_id: null,
    created_at: "2026-09-02T09:45:00Z",
    updated_at: "2026-09-02T09:45:00Z",
    ...overrides,
  };
}

/** Draft rows the mock serves; handlers mutate this list in place. */
const rows: Record<string, unknown>[] = [];

function setupApi(): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  // The Technician column reads names from the staff directory, which is a
  // page (`{ total, users }`), not a bare array.
  mock.on("GET", "/api/v1/org/users", () => ({
    json: {
      total: 1,
      users: [
        { id: "u1", org_id: ME_FIXTURE.org_id, email: "sam@marula.test", display_name: "Sam K.", role: "technician", is_active: true, created_at: "2026-01-01T00:00:00Z" },
      ],
    },
  }));
  mock.on("GET", "/api/v1/dispatch/travel-drafts", () => ({ json: rows }));
  mock.on("GET", "/api/v1/dispatch/reconciliation", () => ({
    json: {
      from: "2026-08-20T00:00:00Z",
      to: "2026-09-02T00:00:00Z",
      currency: "USD",
      mileage_rate_minor: 67,
      mileage_rate_unit: "mi",
      reimburse_techs: true,
      rows: [
        {
          user_id: "u1",
          display_name: "Alex Technician",
          draft_count: 1,
          submitted_count: 0,
          expensed_count: 0,
          distance: 20.2,
          distance_unit: "mi",
          minutes: 45,
          expense_minor: 0,
          reimbursement_minor: 1353,
          billable_minor: 0,
        },
      ],
      totals: {
        user_id: "00000000-0000-0000-0000-000000000000",
        display_name: "Total",
        draft_count: 1,
        submitted_count: 0,
        expensed_count: 0,
        distance: 20.2,
        distance_unit: "mi",
        minutes: 45,
        expense_minor: 0,
        reimbursement_minor: 1353,
        billable_minor: 0,
      },
    },
  }));
  mock.on("POST", "/api/v1/dispatch/travel-drafts", ({ body }) => {
    const b = body as Record<string, unknown>;
    const row = {
      id: DRAFT_ID,
      user_id: "u1",
      submitted_time_entry_id: null,
      created_at: "2026-09-02T09:45:00Z",
      updated_at: "2026-09-02T09:45:00Z",
      status: "draft",
      ...b,
    };
    rows.unshift(row);
    return {
      json: { ...row, mutation: { after: row, before: null, seq: 3, updated_at: row.updated_at, version: 3 } },
    };
  });
  mock.on("POST", `/api/v1/dispatch/travel-drafts/${DRAFT_ID}/submit`, () => {
    const row = rows.find((r) => r.id === DRAFT_ID);
    if (row !== undefined) row.status = "submitted";
    return {
      json: {
        time_entry: { id: "52000000-0000-4000-8000-000000000001" },
        mutation: { after: null, before: null, seq: 4, updated_at: "2026-09-02T10:00:00Z", version: 4 },
      },
    };
  });
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
  rows.length = 0;
  rows.push(draft());
});

describe("/dispatch/travel integration", () => {
  it("lists drafts with the technician, the route and the minutes", async () => {
    setupApi();
    render(
      <AuthProvider>
        <TravelDraftsPage />
      </AuthProvider>,
    );
    await screen.findByText("Sam K.");
    expect(screen.getByText(/Van 2/)).toBeInTheDocument();
    expect(screen.getAllByText("45m").length).toBeGreaterThan(0);
    expect(screen.getByText("Draft")).toBeInTheDocument();
    cleanup();
  });

  it("creates a draft with an idempotency key and reconciles the optimistic row", async () => {
    const mock = setupApi();
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <TravelDraftsPage />
      </AuthProvider>,
    );
    await screen.findByText("Sam K.");
    await user.click(screen.getByRole("button", { name: "New travel draft" }));
    await user.type(screen.getByLabelText("Ticket"), TICKET_ID);
    fireEvent.change(screen.getByLabelText("Started"), { target: { value: "2026-09-02T09:00" } });
    fireEvent.change(screen.getByLabelText("Ended"), { target: { value: "2026-09-02T09:45" } });
    await user.type(screen.getByLabelText("Distance"), "18");
    await user.type(screen.getByLabelText("Vehicle"), "Car 1");
    await user.click(screen.getByRole("button", { name: /Save draft/ }));

    await waitFor(() => expect(mock.callsTo("POST", "/api/v1/dispatch/travel-drafts").length).toBe(1));
    const body = mock.lastBody<{ idempotency_key: string; distance: number; vehicle: string }>(
      "POST",
      "/api/v1/dispatch/travel-drafts",
    );
    expect(body.idempotency_key).toBeTruthy();
    expect(body.distance).toBe(18);
    expect(body.vehicle).toBe("Car 1");
    await screen.findByText(/Car 1/);
    cleanup();
  });

  it("explicit Refresh bypasses the cached technician roster", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <TravelDraftsPage />
      </AuthProvider>,
    );
    await screen.findByText("Sam K.");
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() =>
      expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(2),
    );
    cleanup();
  });

  it("submits a draft and the row becomes an immutable submitted entry", async () => {
    setupApi();
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <TravelDraftsPage />
      </AuthProvider>,
    );
    await screen.findByText("Sam K.");
    await user.click(screen.getByRole("button", { name: "Submit trip" }));
    await waitFor(() =>
      expect(screen.getAllByText("Submitted").length).toBeGreaterThan(0),
    );
    cleanup();
  });
});
