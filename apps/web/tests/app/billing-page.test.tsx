// Integration test: /billing — invoice list filtering, invoice-run
// preview + create through the instant-first envelope, and run history.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { AuthProvider } from "../../lib/api";
import BillingPage from "../../app/billing/page";
import InvoiceDetailPage from "../../app/billing/[id]/page";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/billing",
  useParams: () => ({ id: "40000000-0000-4000-8000-000000000001" }),
}));

const INV_ID = "40000000-0000-4000-8000-000000000001";
const RUN_ID = "41000000-0000-4000-8000-000000000001";

/** What the page's owner route needs: the ledger read, the money reads, and
 *  the run's own gate (`invoicing:create`). */
const OWNER_PERMISSIONS = [
  "financial:read",
  "commercial:view",
  "commercial:create",
  "invoicing:create",
  "clients:view",
];

/** The bookkeeper preset: the full invoicing matrix, commercial visibility
 *  only, and financial visibility. The run is an invoicing action, so this
 *  role reaches the composer without `commercial:create`. */
const BOOKKEEPER_PERMISSIONS = [
  "financial:read",
  "commercial:view",
  "invoicing:create",
  "clients:view",
];

/** A technician preset, abbreviated: ticket and client reads, no financial
 *  visibility and no commercial matrix. */
const TECHNICIAN_PERMISSIONS = ["tickets:view", "clients:view"];

/** Run rows the mock serves; the POST handler prepends the new run. */
const runRows: Record<string, unknown>[] = [
  {
    id: RUN_ID,
    org_id: "org",
    number: "RUN-000001",
    period_from: "2026-08-01",
    period_to: "2026-08-31",
    due_in_days: 30,
    invoice_count: 2,
    total_minor: 15000,
    currency: "USD",
    created_at: "2026-09-01T00:00:00Z",
    created_by: null,
  },
];

function invoice(overrides: Record<string, unknown> = {}) {
  return {
    id: INV_ID,
    org_id: "org",
    number: "INV-000001",
    client_id: "c1",
    contract_id: "ct1",
    currency: "USD",
    status: "issued",
    issued_at: "2026-09-01",
    due_on: "2026-10-01",
    total_minor: 15000,
    total_paid_minor: 5000,
    dunning_state: "none",
    dunning_note: null,
    dunning_updated_at: null,
    period_from: "2026-08-01",
    period_to: "2026-08-31",
    run_id: RUN_ID,
    notes: null,
    created_at: "2026-09-01T00:00:00Z",
    created_by: null,
    updated_at: "2026-09-01T00:00:00Z",
    ...overrides,
  };
}

function setupApi(permissions: readonly string[] = OWNER_PERMISSIONS): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: { ...ME_FIXTURE, permissions } }));
  mock.on("GET", "/api/v1/invoices", () => ({
    json: [
      invoice(),
      invoice({ id: "40000000-0000-4000-8000-000000000002", number: "INV-000002", status: "paid", dunning_state: "overdue" }),
    ],
  }));
  mock.on("GET", "/api/v1/billing/invoice-runs", () => ({ json: runRows }));
  mock.on("GET", "/api/v1/project-invoice-candidates", () => ({ json: [] }));
  mock.on("GET", "/api/v1/billing/preview", ({ query }) => ({
    json: {
      from: query.from ?? "2026-08-01",
      to: query.to ?? "2026-08-31",
      total_minor: 42000,
      evaluations: [
        {
          contract_id: "ct1",
          contract_number: "CT-001",
          client_id: "c1",
          contract_type: "tm",
          currency: "USD",
          from: "2026-08-01",
          to: "2026-08-31",
          lines: [],
          total_minor: 42000,
        },
      ],
    },
  }));
  mock.on("POST", "/api/v1/billing/invoice-runs", () => {
    const run = {
      id: RUN_ID,
      org_id: "org",
      number: "RUN-000002",
      period_from: "2026-08-01",
      period_to: "2026-08-31",
      due_in_days: 30,
      invoice_count: 1,
      total_minor: 42000,
      currency: "USD",
      created_at: "2026-09-03T00:00:00Z",
      created_by: null,
    };
    runRows.unshift(run);
    return {
      json: {
        run,
        invoices: [],
        mutation: {
          after: null,
          before: null,
          seq: 7,
          updated_at: "2026-09-03T00:00:00Z",
          version: 7,
          idempotency_key: "k",
        },
      },
    };
  });
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("/billing integration", () => {
  it("lists invoices with status/dunning columns and run history", async () => {
    setupApi();
    render(
      <AuthProvider>
        <BillingPage />
      </AuthProvider>,
    );
    await screen.findByText("INV-000001");
    expect(screen.getByText("INV-000002")).toBeInTheDocument();
    expect(screen.getByText("RUN-000001")).toBeInTheDocument();
    // An owner holds the run's gate, so the composer stays reachable.
    expect(screen.getByRole("button", { name: "New invoice run" })).toBeInTheDocument();
    cleanup();
  });

  it("shows a bookkeeper the run control without commercial:create", async () => {
    setupApi(BOOKKEEPER_PERMISSIONS);
    render(
      <AuthProvider>
        <BillingPage />
      </AuthProvider>,
    );
    await screen.findByText("INV-000001");
    expect(screen.getByText("RUN-000001")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "New invoice run" })).toBeInTheDocument();
    cleanup();
  });

  it("previews a window then issues a run with idempotency key, reconciling from the envelope", async () => {
    const mock = setupApi();
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <BillingPage />
      </AuthProvider>,
    );
    await screen.findByText("INV-000001");
    await user.click(screen.getByRole("button", { name: "New invoice run" }));
    await user.click(screen.getByRole("button", { name: /Preview/ }));
    await screen.findByText(/1 billable contract/);
    const fromValue = (screen.getByLabelText("From") as HTMLInputElement).value;
    const toValue = (screen.getByLabelText("To") as HTMLInputElement).value;
    await user.click(screen.getByRole("button", { name: /Issue invoices/ }));

    await waitFor(() => expect(mock.callsTo("POST", "/api/v1/billing/invoice-runs").length).toBe(1));
    const body = mock.lastBody<{ idempotency_key: string; from: string; to: string }>(
      "POST",
      "/api/v1/billing/invoice-runs",
    );
    expect(body.idempotency_key).toBeTruthy();
    expect(body.from).toBe(fromValue);
    expect(body.to).toBe(toValue);
    // The envelope reconciles: the authoritative run number replaces the row.
    await screen.findByText("RUN-000002");
    cleanup();
  });

  it("refuses a technician with typed copy and never fires the doomed reads", async () => {
    const mock = setupApi(TECHNICIAN_PERMISSIONS);
    render(
      <AuthProvider>
        <BillingPage />
      </AuthProvider>,
    );

    await screen.findByText(/does not include financial visibility/);
    // The limit is named, and so is who can grant it.
    expect(screen.getByText(/An owner or admin can grant it/)).toBeInTheDocument();
    // A permission answer, never the transient-failure line.
    expect(screen.queryByText(/try reloading/i)).toBeNull();
    // Nothing was asked of the page's four reads, so there is nothing for the
    // network panel to show.
    expect(mock.callsTo("GET", "/api/v1/invoices")).toHaveLength(0);
    expect(mock.callsTo("GET", "/api/v1/billing/invoice-runs")).toHaveLength(0);
    expect(mock.callsTo("GET", "/api/v1/invoice-candidates")).toHaveLength(0);
    expect(mock.callsTo("GET", "/api/v1/project-invoice-candidates")).toHaveLength(0);
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(0);
    // The run control follows the route's gate: absent, not disabled.
    expect(screen.queryByRole("button", { name: "New invoice run" })).toBeNull();
    cleanup();
  });

  it("maps a 403 on the ledger read onto the typed refusal, not a reload prompt", async () => {
    // A custom role that holds financial visibility but not the commercial
    // matrix: the page's own check passes and the server answers the read with
    // a 403, which must still read as a permission answer.
    const mock = setupApi(["financial:read"]);
    mock.on("GET", "/api/v1/invoices", () => ({
      status: 403,
      json: { reason: "forbidden", message: "missing permission: commercial:view" },
    }));
    render(
      <AuthProvider>
        <BillingPage />
      </AuthProvider>,
    );

    await screen.findByText(/needs commercial visibility/);
    expect(screen.queryByText(/try reloading/i)).toBeNull();
    expect(mock.callsTo("GET", "/api/v1/invoices")).toHaveLength(1);
    cleanup();
  });

  it("issues a draft invoice through the envelope and shows the issued status", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: { ...ME_FIXTURE, permissions: OWNER_PERMISSIONS } }));
    const draft = invoice({ status: "draft", issued_at: "2026-09-01", due_on: "2026-10-01", total_paid_minor: 0 });
    mock.on("GET", `/api/v1/invoices/${INV_ID}`, () => ({
      json: { ...draft, lines: [], payments: [] },
    }));
    mock.on("POST", `/api/v1/invoices/${INV_ID}/issue`, () => ({
      json: {
        ...draft,
        status: "issued",
        mutation: {
          after: null,
          before: null,
          seq: 1,
          updated_at: "2026-09-02T00:00:00Z",
          version: 1,
          idempotency_key: "k",
        },
      },
    }));
    mock.install();
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <InvoiceDetailPage />
      </AuthProvider>,
    );
    const issueButton = await screen.findByTestId("issue-invoice");
    expect(screen.getByRole("button", { name: "Void invoice" })).toBeInTheDocument();
    await user.click(issueButton);
    await waitFor(() =>
      expect(mock.callsTo("POST", `/api/v1/invoices/${INV_ID}/issue`).length).toBe(1),
    );
    const body = mock.lastBody<{ idempotency_key: string }>(
      "POST",
      `/api/v1/invoices/${INV_ID}/issue`,
    );
    expect(body.idempotency_key).toBeTruthy();
    await screen.findByText("Invoice issued.");
  });

  it("lets a draft be voided from the detail surface", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: { ...ME_FIXTURE, permissions: OWNER_PERMISSIONS } }));
    const draft = invoice({ status: "draft", issued_at: "2026-09-01", due_on: "2026-10-01", total_paid_minor: 0 });
    mock.on("GET", `/api/v1/invoices/${INV_ID}`, () => ({
      json: { ...draft, lines: [], payments: [] },
    }));
    mock.on("POST", `/api/v1/invoices/${INV_ID}/void`, () => ({
      json: {
        ...draft,
        status: "void",
        mutation: {
          after: null,
          before: null,
          seq: 1,
          updated_at: "2026-09-02T00:00:00Z",
          version: 1,
          idempotency_key: "k",
        },
      },
    }));
    mock.install();
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <InvoiceDetailPage />
      </AuthProvider>,
    );
    const voidButton = await screen.findByRole("button", { name: "Void invoice" });
    await user.click(voidButton);
    await waitFor(() =>
      expect(mock.callsTo("POST", `/api/v1/invoices/${INV_ID}/void`).length).toBe(1),
    );
    await screen.findByText("Invoice voided.");
  });

  it("renders a project candidate with its project link and keeps ticket labels for ticket rows", async () => {
    const mock = setupApi();
    mock.on("GET", "/api/v1/invoice-candidates", () => ({
      json: [
        {
          ticket_id: "00000000-0000-4000-8000-0000000000t1",
          ticket_number: "T-42",
          ticket_title: "Printer down",
          client_id: "c1",
          source: "cost",
          line_id: "00000000-0000-4000-8000-0000000000a1",
          description: "Ticket parts",
          amount_minor: 100,
          currency: "USD",
        },
      ],
    }));
    mock.on("GET", "/api/v1/project-invoice-candidates", () => ({
      json: [
        {
          project_id: "00000000-0000-4000-8000-0000000000p1",
          project_name: "Office rollout",
          client_id: "c1",
          source: "cost",
          line_id: "00000000-0000-4000-8000-0000000000a2",
          description: "Direct stock draw",
          amount_minor: 200,
          currency: "USD",
        },
      ],
    }));
    render(
      <AuthProvider>
        <BillingPage />
      </AuthProvider>,
    );
    await screen.findByText("INV-000001");
    const card = await screen.findByTestId("billing-candidates");
    await waitFor(() => expect(card).toHaveTextContent("Direct stock draw"));
    const ticketLink = within(card).getByRole("link", { name: /T-42 Printer down/ });
    expect(ticketLink).toHaveAttribute("href", "/tickets/00000000-0000-4000-8000-0000000000t1");
    const projectLink = within(card).getByTestId("candidate-project-00000000-0000-4000-8000-0000000000a2");
    expect(projectLink).toHaveTextContent("Office rollout");
    expect(projectLink).toHaveAttribute("href", "/projects/00000000-0000-4000-8000-0000000000p1");
    expect(mock.callsTo("GET", "/api/v1/project-invoice-candidates")).toHaveLength(1);
    cleanup();
  });
});
