// Weight-aware surfaces: the stock board and create dialog, the purchasing
// create dialog and the e-waste register all read and label weights in the
// organisation unit.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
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
});
