// Weight-aware surfaces: the stock board and create dialog, the purchasing
// create dialog and the e-waste register all read and label weights in the
// organisation unit.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { AuthProvider } from "../../lib/api";
import StockPage from "../../app/stock/page";
import PurchasingPage from "../../app/purchasing/page";
import EwastePage from "../../app/stock/ewaste/page";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/stock",
  useParams: () => ({ id: "item-1" }),
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

function mockOrg(unit: string): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  mock.on("GET", "/api/v1/settings/org", () => ({
    json: [{ key: "inventory.weight_unit", value: unit }],
  }));
  mock.on("GET", "/api/v1/clients", () => ({ json: [] }));
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

afterEach(() => {
  cleanup();
});

describe("weight-aware surfaces", () => {
  it("stock board displays weight and the create dialog labels the organisation unit", async () => {
    const user = userEvent.setup();
    const mock = mockOrg("kg");
    mock.on("GET", "/api/v1/stock-items", () => ({
      json: [
        {
          id: "item-1",
          org_id: "org-1",
          name: "Copper spool",
          sku: "SPOOL-1",
          catalog_item_id: null,
          part_number: null,
          kind: "consumable",
          is_tool: false,
          unit: "each",
          currency: "USD",
          last_unit_cost_minor: null,
          weight: { value: "1.5", unit: "kg", weight_ng: "1500000000000" },
          active: true,
          created_by: null,
          created_at: "2026-12-01T00:00:00Z",
          updated_at: "2026-12-01T00:00:00Z",
        },
      ],
    }));
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-locations", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-serials", () => ({ json: [] }));
    mock.on("GET", "/api/v1/catalog-items", () => ({ json: [] }));
    mock.on("GET", "/api/v1/tickets", () => ({ json: [] }));

    render(
      <AuthProvider>
        <StockPage />
      </AuthProvider>,
    );

    expect(await screen.findByText("1.5 kg")).toBeInTheDocument();
    await user.click(screen.getByTestId("stock-new-item"));
    expect(await screen.findByLabelText("Per-unit weight (kg)")).toBeInTheDocument();
  });

  it("purchasing create labels the order unit and every line weight input", async () => {
    const user = userEvent.setup();
    const mock = mockOrg("lb");
    mock.on("GET", "/api/v1/purchase-orders", () => ({ json: [] }));
    mock.on("GET", "/api/v1/vendors", () => ({ json: [] }));
    mock.on("GET", "/api/v1/projects", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-items", () => ({ json: [] }));

    render(
      <AuthProvider>
        <PurchasingPage />
      </AuthProvider>,
    );

    await user.click(await screen.findByTestId("purchasing-new"));
    expect(await screen.findByLabelText("Order weight unit")).toBeInTheDocument();
    expect(await screen.findByLabelText("Weight (lb)")).toBeInTheDocument();
  });

  it("e-waste shows balances in the organisation unit and labels the weight field with it", async () => {
    const user = userEvent.setup();
    const mock = mockOrg("kg");
    mock.on("GET", "/api/v1/ewaste/intakes", () => ({
      json: [
        {
          intake: {
            id: "intake-1",
            client_id: "client-1",
            site_id: null,
            ticket_id: null,
            reference: "EW-1",
            received_at: "2026-12-01T00:00:00Z",
            received_by_name: "Dana",
            received_by_user_id: null,
            signature_document_id: null,
            document_reference: null,
            data_destruction_required: false,
            hazard_flags: [],
            notes: null,
            status: "open",
            closed_at: null,
            closed_by: null,
            created_by: null,
            created_at: "2026-12-01T00:00:00Z",
            updated_at: "2026-12-01T00:00:00Z",
          },
          line_count: 1,
          total_in: { value: "2", unit: "kg", weight_ng: "2000000000000" },
          total_out: { value: "0", unit: "kg", weight_ng: "0" },
          remaining: { value: "2", unit: "kg", weight_ng: "2000000000000" },
          version: 1,
        },
      ],
    }));

    render(
      <AuthProvider>
        <EwastePage />
      </AuthProvider>,
    );

    expect(await screen.findByText(/2 kg held here/)).toBeInTheDocument();
    expect(screen.getAllByText("2 kg").length).toBeGreaterThan(0);
    await user.click(screen.getByTestId("ewaste-new"));
    expect(await screen.findByLabelText("Weight (kg)")).toBeInTheDocument();
  });

  it("surfaces a failed organisation weight-unit read instead of silently using grams", async () => {
    const user = userEvent.setup();
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/settings/org", () => ({
      status: 500,
      json: { error: { message: "boom" } },
    }));
    mock.on("GET", "/api/v1/clients", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-items", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-locations", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-serials", () => ({ json: [] }));
    mock.on("GET", "/api/v1/catalog-items", () => ({ json: [] }));
    mock.on("GET", "/api/v1/tickets", () => ({ json: [] }));
    mock.install();

    render(
      <AuthProvider>
        <StockPage />
      </AuthProvider>,
    );

    await user.click(await screen.findByTestId("stock-new-item"));
    expect(await screen.findByLabelText("Per-unit weight (g)")).toBeInTheDocument();
    expect(
      await screen.findByText("Could not load the organisation weight unit; using g."),
    ).toBeInTheDocument();
  });

  it("disables weight entry until the organisation unit resolves", async () => {
    const user = userEvent.setup();
    const mock = new MockApi();
    let calls = 0;
    const gate = deferred<{ json: unknown[] }>();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/settings/org", () => {
      calls += 1;
      // The shell bootstrap asks first; the page hook asks second and stays
      // pending so the loading state is observable.
      if (calls === 1) return { json: [] };
      return gate.promise;
    });
    mock.on("GET", "/api/v1/clients", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-items", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-locations", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-serials", () => ({ json: [] }));
    mock.on("GET", "/api/v1/catalog-items", () => ({ json: [] }));
    mock.on("GET", "/api/v1/tickets", () => ({ json: [] }));
    mock.install();

    render(
      <AuthProvider>
        <StockPage />
      </AuthProvider>,
    );

    await user.click(await screen.findByTestId("stock-new-item"));
    expect(await screen.findByTestId("stock-weight")).toBeDisabled();
    gate.resolve({ json: [{ key: "inventory.weight_unit", value: "kg" }] });
    expect(await screen.findByLabelText("Per-unit weight (kg)")).toBeInTheDocument();
    expect(screen.getByTestId("stock-weight")).not.toBeDisabled();
  });

  it("keeps the canonical remainder when a dirty pound disposition display is unchanged", async () => {
    const user = userEvent.setup();
    const mock = mockOrg("lb");
    const intake = {
      id: "intake-1",
      client_id: "client-1",
      site_id: null,
      ticket_id: null,
      reference: "EW-1",
      received_at: "2026-12-01T00:00:00Z",
      received_by_name: "Dana",
      received_by_user_id: null,
      signature_document_id: null,
      document_reference: null,
      data_destruction_required: false,
      hazard_flags: [],
      notes: null,
      status: "open",
      closed_at: null,
      closed_by: null,
      created_by: null,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    };
    const remaining = { value: "1.102311310924", unit: "lb", weight_ng: "500000000000" };
    const zero = { value: "0", unit: "lb", weight_ng: "0" };
    mock.on("GET", "/api/v1/ewaste/intakes", () => ({
      json: [
        {
          intake,
          line_count: 1,
          total_in: remaining,
          total_out: zero,
          remaining,
          version: 1,
        },
      ],
    }));
    mock.on("GET", "/api/v1/ewaste/intakes/intake-1", () => ({
      json: {
        intake,
        lines: [
          {
            id: "line-1",
            intake_id: "intake-1",
            line_kind: "lot",
            serial_id: null,
            device_asset_id: null,
            lot_label: "L1",
            category: "Laptop",
            weight: remaining,
            disposed_weight: zero,
            remaining_weight: remaining,
            quantity: 1,
            data_bearing: false,
            destruction_status: "not_required",
            destruction_completed_at: null,
            destruction_completed_by: null,
            destruction_document_id: null,
            created_by: null,
            created_at: "2026-12-01T00:00:00Z",
            updated_at: "2026-12-01T00:00:00Z",
          },
        ],
        events: [],
        dispositions: [],
        balance: { total_in: remaining, total_out: zero, remaining, by_pathway: [] },
        version: 1,
      },
    }));
    mock.on("POST", "/api/v1/ewaste/intakes/intake-1/dispositions", () => ({
      status: 422,
      json: { error: { message: "stop after capture" } },
    }));

    render(
      <AuthProvider>
        <EwastePage />
      </AuthProvider>,
    );

    await user.click(await screen.findByRole("button", { name: "Open" }));
    await user.click(await screen.findByRole("button", { name: /Dispose/ }));
    const input = await screen.findByTestId("ewaste-dispose-weight");
    expect(input).toHaveValue("1.102311310924");
    // Move the controlled value away and back so React marks the field dirty
    // with the original display text; a same-value change is suppressed.
    fireEvent.change(input, { target: { value: "2" } });
    fireEvent.change(input, { target: { value: "1.102311310924" } });
    await user.click(screen.getByTestId("ewaste-dispose-save"));
    await waitFor(() => {
      expect(
        mock.callsTo("POST", "/api/v1/ewaste/intakes/intake-1/dispositions"),
      ).toHaveLength(1);
    });
    const body = mock.lastBody<{ weight: { weight_ng?: string } }>(
      "POST",
      "/api/v1/ewaste/intakes/intake-1/dispositions",
    );
    expect(body.weight).toEqual({ weight_ng: "500000000000" });
  });
});
