// MovementDialog — context-embedding extensions (Wave 32 lane 6,
// `p32-stock-flows-context`): the scan fill, the ticket picker for
// stockroom dispatch, and the fixed-ticket ticket-side mode.
//
// Load-bearing assertions: a scan fills the form and NEVER records a
// movement; the ticket picker appears only when a stock/receiving context
// offers ticket options, never on the receive leg, and never when the
// ticket is already fixed.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ComponentProps } from "react";
import type { components } from "@marula-core/sdk";
import { AuthProvider } from "../../lib/api";
import { MovementDialog } from "../../components/stock/movement-dialog";
import { MockApi, ME_FIXTURE, seedAuthTokens } from "../helpers/mock-api";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

const ITEM = {
  id: "00000000-0000-4000-8000-000000000010",
  name: "Cat6 patch cable (1 m)",
  kind: "consumable",
  unit: "each",
  sku: "C6-1M",
  part_number: null,
  active: true,
  is_tool: false,
  currency: "USD",
  last_unit_cost_minor: null,
} as unknown as components["schemas"]["StockItemView"];

const ITEM_B = {
  ...ITEM,
  id: "00000000-0000-4000-8000-000000000011",
  name: "Faceplate (2 port)",
  sku: "FP-2",
} as unknown as components["schemas"]["StockItemView"];

const LOCATION = {
  id: "00000000-0000-4000-8000-000000000020",
  name: "Main shelf",
  kind: "shelf",
  active: true,
} as unknown as components["schemas"]["StockLocationView"];

const RESOLUTION = {
  input: "C6-1M",
  kind: "stock_item",
  entity_id: ITEM.id,
  stock_item_id: ITEM.id,
  serial_id: null,
  location_id: null,
  device_asset_id: null,
  display_name: "Cat6 patch cable (1 m)",
  secondary: "C6-1M",
  deep_link: `marula://stock-item/${ITEM.id}`,
  is_tool: false,
  item_kind: "consumable",
  serial_status: null,
  candidates: [],
};

const TICKET_OPTIONS = [
  { id: "00000000-0000-4000-8000-000000000030", label: "T-42 · Printer down" },
];

function mockBackend(): MockApi {
  const mock = new MockApi();
  seedAuthTokens();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  mock.on("POST", "/api/v1/scan/resolve", () => ({ json: RESOLUTION }));
  mock.install();
  return mock;
}

function typeBurst(target: HTMLElement, text: string) {
  for (const key of text) {
    fireEvent.keyDown(target, { key });
    if (target instanceof HTMLInputElement) {
      fireEvent.change(target, { target: { value: target.value + key } });
    }
  }
  fireEvent.keyDown(target, { key: "Enter" });
}

function renderDialog(overrides: Partial<ComponentProps<typeof MovementDialog>> = {}) {
  const onRecorded = vi.fn();
  render(
    <AuthProvider>
      <MovementDialog
        open
        onOpenChange={() => {}}
        items={[ITEM]}
        locations={[LOCATION]}
        scanSurface="ticket-parts"
        onRecorded={onRecorded}
        {...overrides}
      />
    </AuthProvider>,
  );
  return { onRecorded };
}

describe("MovementDialog context embedding", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("offers the ticket picker only where a ticket is not already fixed", () => {
    mockBackend();
    renderDialog({ initialKind: "consume", ticketOptions: TICKET_OPTIONS });
    expect(screen.getByTestId("movement-ticket")).toBeInTheDocument();
    expect(screen.queryByTestId("movement-ticket-anchor")).toBeNull();
  });

  it("hides the picker on a fixed-ticket surface and anchors the movement", () => {
    mockBackend();
    renderDialog({ initialKind: "consume", ticketId: TICKET_OPTIONS[0]?.id });
    expect(screen.queryByTestId("movement-ticket")).toBeNull();
    expect(screen.queryByTestId("movement-project")).toBeNull();
    expect(screen.getByTestId("movement-ticket-anchor")).toBeInTheDocument();
  });

  it("does not offer a ticket picker on the receive leg", () => {
    mockBackend();
    renderDialog({ initialKind: "receive", ticketOptions: TICKET_OPTIONS });
    expect(screen.queryByTestId("movement-ticket")).toBeNull();
    expect(screen.queryByTestId("movement-project")).toBeNull();
  });

  it("fills the item from a scan and records nothing on its own", async () => {
    const mock = mockBackend();
    renderDialog({ initialKind: "consume" });
    const input = screen.getByTestId("scan-input");
    input.focus();
    typeBurst(input, "C6-1M");
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/scan/resolve")).toHaveLength(1);
    });
    // No movement was written by the scan itself.
    expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(0);
    expect(mock.callsTo("POST", "/api/v1/stock/receive")).toHaveLength(0);
    // The scanned item is staged: submitting without a location fails on
    // the location step, not on "Pick an item."
    fireEvent.click(screen.getByTestId("movement-save"));
    await waitFor(() => {
      expect(screen.getByTestId("movement-error").textContent).toContain("source location");
    });
    expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(0);
  });
});

describe("MovementDialog currency exponent", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("stores a JPY receive cost in whole-yen minor units", async () => {
    const mock = mockBackend();
    const yenItem = {
      ...ITEM,
      id: "00000000-0000-4000-8000-000000000012",
      name: "Yen fixture",
      currency: "JPY",
    } as unknown as components["schemas"]["StockItemView"];
    mock.on("POST", "/api/v1/stock/receive", () => ({ json: {} }));
    renderDialog({ initialKind: "receive", initialItemId: yenItem.id, items: [yenItem] });

    fireEvent.click(screen.getByLabelText("Receive into"));
    fireEvent.click(await screen.findByRole("option", { name: "Main shelf" }));
    fireEvent.change(screen.getByTestId("movement-cost"), { target: { value: "1000" } });
    fireEvent.click(screen.getByTestId("movement-save"));

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/receive")).toHaveLength(1);
    });
    expect(
      mock.lastBody<{ unit_cost_minor: number }>("POST", "/api/v1/stock/receive")
        .unit_cost_minor,
    ).toBe(1000);
  });
});

async function pickUseLocation() {
  fireEvent.click(screen.getByLabelText("Use from"));
  fireEvent.click(await screen.findByRole("option", { name: "Main shelf" }));
}

function ticketConsume() {
  return {
    initialKind: "consume" as const,
    initialItemId: ITEM.id,
    ticketId: TICKET_OPTIONS[0]?.id,
  };
}

describe("MovementDialog ticket consume billing", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("offers the non-billable path and sends billable false", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", () => ({ json: {} }));
    renderDialog(ticketConsume());

    const toggle = screen.getByTestId("movement-billable");
    expect(toggle).toHaveAttribute("aria-checked", "true");
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(screen.getByTestId("movement-ticket-anchor").textContent).toContain("Records on");

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(1);
    });
    expect(
      mock.lastBody<{ billable?: boolean }>("POST", "/api/v1/stock/consume").billable,
    ).toBe(false);
  });

  it("names the stocked-cost remedy and records the retry as not billable", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", ({ body }) => {
      if ((body as { billable?: boolean }).billable === false) return { json: {} };
      return {
        status: 409,
        json: {
          error: {
            code: 409,
            reason: "conflict",
            message:
              "this item has no stocked cost; receive it with a unit cost or record the use as not billable",
          },
        },
      };
    });
    renderDialog(ticketConsume());

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));

    const error = await screen.findByTestId("movement-error");
    expect(error.textContent).toContain("no stocked cost");
    expect(error.textContent).toContain("not billable");
    // The generic stale-edit line is not the answer here.
    expect(error.textContent).not.toContain("Refresh");

    fireEvent.click(screen.getByTestId("movement-record-not-billable"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(2);
    });
    expect(
      mock.lastBody<{ billable?: boolean }>("POST", "/api/v1/stock/consume").billable,
    ).toBe(false);
    expect(screen.queryByTestId("movement-error")).toBeNull();
  });

  it("clears the stocked-cost remedy when a scan selects another item", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", () => ({
      status: 409,
      json: {
        error: {
          code: 409,
          reason: "conflict",
          message: "this item has no stocked cost; receive it with a unit cost",
        },
      },
    }));
    renderDialog(ticketConsume());

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));
    await screen.findByTestId("movement-record-not-billable");

    mock.on("POST", "/api/v1/scan/resolve", () => ({
      json: {
        ...RESOLUTION,
        input: "FP-2",
        entity_id: ITEM_B.id,
        stock_item_id: ITEM_B.id,
        display_name: ITEM_B.name,
        secondary: "FP-2",
      },
    }));
    const input = screen.getByTestId("scan-input");
    input.focus();
    typeBurst(input, "FP-2");
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/scan/resolve")).toHaveLength(1);
    });

    expect(screen.queryByTestId("movement-record-not-billable")).toBeNull();
    expect(screen.queryByTestId("movement-error")).toBeNull();
  });

  it("keeps the stocked-cost remedy when a scan resolves the same item", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", () => ({
      status: 409,
      json: {
        error: {
          code: 409,
          reason: "conflict",
          message: "this item has no stocked cost; receive it with a unit cost",
        },
      },
    }));
    renderDialog(ticketConsume());

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));
    await screen.findByTestId("movement-record-not-billable");

    const input = screen.getByTestId("scan-input");
    input.focus();
    typeBurst(input, "C6-1M");
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/scan/resolve")).toHaveLength(1);
    });

    expect(screen.getByTestId("movement-record-not-billable")).toBeInTheDocument();
    expect(screen.getByTestId("movement-error").textContent).toContain("no stocked cost");
  });

  it("ignores a refusal that resolves after the item selection changed", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    mock.on("POST", "/api/v1/stock/consume", async () => {
      await gate;
      return {
        status: 409,
        json: {
          error: {
            code: 409,
            reason: "conflict",
            message: "this item has no stocked cost; receive it with a unit cost",
          },
        },
      };
    });
    renderDialog({ ...ticketConsume(), items: [ITEM, ITEM_B] });

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));

    fireEvent.click(screen.getByLabelText("Item"));
    fireEvent.click(await screen.findByRole("option", { name: ITEM_B.name }));
    release?.();

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(1);
    });
    expect(screen.queryByTestId("movement-record-not-billable")).toBeNull();
    expect(screen.queryByTestId("movement-error")).toBeNull();
  });

  it("ignores a refusal that resolves after the selection left and returned", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    mock.on("POST", "/api/v1/stock/consume", async () => {
      await gate;
      return {
        status: 409,
        json: {
          error: {
            code: 409,
            reason: "conflict",
            message: "this item has no stocked cost; receive it with a unit cost",
          },
        },
      };
    });
    renderDialog({ ...ticketConsume(), items: [ITEM, ITEM_B] });

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));

    fireEvent.click(screen.getByLabelText("Item"));
    fireEvent.click(await screen.findByRole("option", { name: ITEM_B.name }));
    fireEvent.click(screen.getByLabelText("Item"));
    fireEvent.click(await screen.findByRole("option", { name: ITEM.name }));
    release?.();

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(1);
    });
    expect(screen.queryByTestId("movement-record-not-billable")).toBeNull();
    expect(screen.queryByTestId("movement-error")).toBeNull();
  });

  it("ignores a refusal that resolves after the movement kind changed", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    mock.on("POST", "/api/v1/stock/consume", async () => {
      await gate;
      return {
        status: 409,
        json: {
          error: {
            code: 409,
            reason: "conflict",
            message: "this item has no stocked cost; receive it with a unit cost",
          },
        },
      };
    });
    renderDialog(ticketConsume());

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));
    fireEvent.click(screen.getByTestId("movement-kind-adjust"));
    release?.();

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(1);
    });
    expect(screen.queryByTestId("movement-record-not-billable")).toBeNull();
    expect(screen.queryByTestId("movement-error")).toBeNull();
  });

  it("keeps a different consume conflict on the shared refusal path", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", () => ({
      status: 409,
      json: {
        error: {
          code: 409,
          reason: "conflict",
          message: "insufficient stock for movement 42",
        },
      },
    }));
    renderDialog(ticketConsume());

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));

    const error = await screen.findByTestId("movement-error");
    expect(error.textContent).toContain("insufficient stock");
    expect(screen.queryByTestId("movement-record-not-billable")).toBeNull();
  });
});

const PROJECT_OPTIONS = [{ id: "00000000-0000-4000-8000-000000000040", name: "Office rollout" }];

function pickProjectConsume() {
  return {
    initialKind: "consume" as const,
    initialItemId: ITEM.id,
    ticketOptions: TICKET_OPTIONS,
  };
}

async function pickProject(name: string) {
  await waitFor(() =>
    expect(screen.getByTestId("movement-project")).not.toHaveAttribute("disabled"),
  );
  fireEvent.click(screen.getByTestId("movement-project"));
  fireEvent.click(await screen.findByRole("option", { name }));
}

describe("MovementDialog direct project draw", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("offers the project picker on a consume leg that is not locked to a ticket", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/projects", () => ({ json: PROJECT_OPTIONS }));
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    renderDialog(pickProjectConsume());
    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/projects")).toHaveLength(1);
    });
    expect(screen.getByTestId("movement-project")).toBeInTheDocument();
  });

  it("submits exactly one parent id for a direct project draw", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/projects", () => ({ json: PROJECT_OPTIONS }));
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", () => ({ json: {} }));
    renderDialog(pickProjectConsume());

    await pickProject("Office rollout");
    expect(screen.getByTestId("movement-project-anchor")).toHaveTextContent("Charges Office rollout");
    expect(screen.getByTestId("movement-billable-block")).toBeInTheDocument();
    expect(screen.getByTestId("movement-billable")).toHaveAttribute("aria-label", "Charge this part to the project");

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(1);
    });
    const body = mock.lastBody<{ ticket_id: string | null; project_id: string | null }>(
      "POST",
      "/api/v1/stock/consume",
    );
    expect(body.project_id).toBe(PROJECT_OPTIONS[0]?.id);
    expect(body.ticket_id).toBeNull();
  });

  it("clears the ticket when a project is chosen and the project when a ticket is chosen", async () => {
    const mock = mockBackend();
    mock.on("GET", "/api/v1/projects", () => ({ json: PROJECT_OPTIONS }));
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    mock.on("POST", "/api/v1/stock/consume", () => ({ json: {} }));
    renderDialog(pickProjectConsume());

    fireEvent.click(screen.getByTestId("movement-ticket"));
    fireEvent.click(await screen.findByRole("option", { name: "T-42 · Printer down" }));
    expect(screen.getByTestId("movement-ticket-anchor")).toBeInTheDocument();

    await pickProject("Office rollout");
    expect(screen.queryByTestId("movement-ticket-anchor")).toBeNull();
    expect(screen.getByTestId("movement-project-anchor")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("movement-ticket"));
    fireEvent.click(await screen.findByRole("option", { name: "T-42 · Printer down" }));
    expect(screen.queryByTestId("movement-project-anchor")).toBeNull();
    expect(screen.getByTestId("movement-ticket-anchor")).toBeInTheDocument();

    await pickUseLocation();
    fireEvent.click(screen.getByTestId("movement-save"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/stock/consume")).toHaveLength(1);
    });
    const body = mock.lastBody<{ ticket_id: string | null; project_id: string | null }>(
      "POST",
      "/api/v1/stock/consume",
    );
    expect(body.ticket_id).toBe(TICKET_OPTIONS[0]?.id);
    expect(body.project_id).toBeNull();
  });

  it("surfaces a project load failure and retries", async () => {
    const mock = mockBackend();
    let attempts = 0;
    mock.on("GET", "/api/v1/projects", () => {
      attempts += 1;
      return attempts === 1
        ? { status: 500, json: { error: { message: "boom" } } }
        : { json: PROJECT_OPTIONS };
    });
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    renderDialog(pickProjectConsume());

    const error = await screen.findByTestId("movement-project-error");
    expect(error).toHaveTextContent("Could not load projects.");
    expect(screen.getByTestId("movement-project")).toHaveAttribute("disabled");

    fireEvent.click(screen.getByTestId("movement-project-retry"));
    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/projects")).toHaveLength(2);
    });
    await waitFor(() => {
      expect(screen.queryByTestId("movement-project-error")).toBeNull();
    });
    expect(screen.getByTestId("movement-project")).not.toHaveAttribute("disabled");
  });

  it("holds the project picker disabled while loading and shows an empty state", async () => {
    const mock = mockBackend();
    const gate = deferred<{ json: unknown[] }>();
    mock.on(
      "GET",
      "/api/v1/projects",
      () => gate.promise,
    );
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    renderDialog(pickProjectConsume());

    await waitFor(() => {
      expect(screen.getByTestId("movement-project")).toHaveAttribute("disabled");
    });
    expect(screen.getByText("Loading projects…")).toBeInTheDocument();
    gate.resolve({ json: [] });
    await waitFor(() => {
      expect(screen.queryByText("Loading projects…")).toBeNull();
    });
    expect(screen.getByTestId("movement-project")).not.toHaveAttribute("disabled");
    expect(screen.getByText("No visible projects to charge.")).toBeInTheDocument();
  });

  it("loads every projects page so a project past the first 200 stays selectable", async () => {
    const mock = mockBackend();
    const projects = Array.from({ length: 201 }, (_, index) => ({
      id: `00000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`,
      name: `Project ${index + 1}`,
    }));
    mock.on("GET", "/api/v1/projects", ({ query }) => {
      const offset = Number(query.offset ?? 0);
      return { json: projects.slice(offset, offset + 200) };
    });
    mock.on("GET", "/api/v1/stock/on-hand", () => ({ json: [{ qty_milli: 5000 }] }));
    renderDialog(pickProjectConsume());

    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/projects")).toHaveLength(2);
    });
    await waitFor(() => {
      expect(screen.getByTestId("movement-project-filter")).toBeInTheDocument();
    });
    fireEvent.change(screen.getByTestId("movement-project-filter"), {
      target: { value: "Project 201" },
    });
    await pickProject("Project 201");
    expect(screen.getByTestId("movement-project-anchor")).toHaveTextContent("Charges Project 201");
  });
});
