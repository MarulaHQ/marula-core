// ReverseUseDialog — the shared confirmation for undoing a stock use.
//
// Load-bearing assertions: the reason is required and rides the reversal body;
// a server refusal stays in the dialog (the invoiced-use message explains the
// credit-note correction); a typed conflict uses the central error copy.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import { ReverseUseDialog } from "../../components/stock/reverse-use-dialog";
import { MockApi, ME_FIXTURE, seedAuthTokens } from "../helpers/mock-api";

const MOVEMENT_ID = "00000000-0000-4000-8000-000000000077";
const REVERSE_PATH = `/api/v1/stock/consume/${MOVEMENT_ID}/reverse-recorded`;

function mockBackend(handler: () => { status?: number; json?: unknown }): MockApi {
  const mock = new MockApi();
  seedAuthTokens();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  mock.on("POST", REVERSE_PATH, handler);
  mock.install();
  return mock;
}

function renderDialog(
  overrides: Partial<{
    onOpenChange: (open: boolean) => void;
    onReversed: () => void;
  }> = {},
) {
  const onOpenChange = overrides.onOpenChange ?? vi.fn();
  const onReversed = overrides.onReversed ?? vi.fn();
  render(
    <AuthProvider>
      <ReverseUseDialog
        open
        onOpenChange={onOpenChange}
        movementId={MOVEMENT_ID}
        qtyLabel="2 each"
        itemName="Patch cable"
        onReversed={onReversed}
      />
    </AuthProvider>,
  );
  return { onOpenChange, onReversed };
}

describe("ReverseUseDialog", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("requires a reason and sends it with the idempotency key", async () => {
    const mock = mockBackend(() => ({ json: { movement: {}, mutation: {} } }));
    const { onReversed, onOpenChange } = renderDialog();

    fireEvent.click(screen.getByTestId("reverse-use-confirm"));
    expect(await screen.findByTestId("reverse-use-error")).toHaveTextContent(
      "Give a short reason",
    );
    expect(mock.callsTo("POST", REVERSE_PATH)).toHaveLength(0);

    fireEvent.change(screen.getByTestId("reverse-use-reason"), {
      target: { value: "wrong quantity recorded" },
    });
    expect(screen.queryByTestId("reverse-use-error")).toBeNull();
    fireEvent.click(screen.getByTestId("reverse-use-confirm"));

    await waitFor(() => {
      expect(mock.callsTo("POST", REVERSE_PATH)).toHaveLength(1);
    });
    const body = mock.lastBody<{ reason: string; idempotency_key: string }>(
      "POST",
      REVERSE_PATH,
    );
    expect(body.reason).toBe("wrong quantity recorded");
    expect(body.idempotency_key).toBeTruthy();
    await waitFor(() => {
      expect(onReversed).toHaveBeenCalledTimes(1);
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
  });

  it("keeps the invoiced-use credit-note refusal in the dialog", async () => {
    mockBackend(() => ({
      status: 409,
      json: {
        error: {
          code: 409,
          reason: "conflict",
          message:
            "that consumption is already on an invoice; issue a credit note instead of reversing it",
        },
      },
    }));
    const { onReversed } = renderDialog();
    fireEvent.change(screen.getByTestId("reverse-use-reason"), {
      target: { value: "wrong job" },
    });
    fireEvent.click(screen.getByTestId("reverse-use-confirm"));

    const error = await screen.findByTestId("reverse-use-error");
    expect(error.textContent).toContain("issue a credit note");
    expect(onReversed).not.toHaveBeenCalled();
  });

  it("keeps the dialog open when an older server answers an empty 405", async () => {
    mockBackend(() => ({ status: 405 }));
    const { onReversed, onOpenChange } = renderDialog();
    fireEvent.change(screen.getByTestId("reverse-use-reason"), {
      target: { value: "wrong quantity" },
    });
    fireEvent.click(screen.getByTestId("reverse-use-confirm"));

    const error = await screen.findByTestId("reverse-use-error");
    expect(error.textContent).toContain("cannot record a reversal reason");
    expect(onReversed).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });

  it("renders a structured 404 as a missing record, not an old server", async () => {
    mockBackend(() => ({
      status: 404,
      json: {
        error: {
          code: 404,
          reason: "not_found",
          message: "not found",
        },
      },
    }));
    const { onReversed } = renderDialog();
    fireEvent.change(screen.getByTestId("reverse-use-reason"), {
      target: { value: "wrong quantity" },
    });
    fireEvent.click(screen.getByTestId("reverse-use-confirm"));

    const error = await screen.findByTestId("reverse-use-error");
    expect(error.textContent).toContain("no longer exists");
    expect(error.textContent).not.toContain("cannot record a reversal reason");
    expect(onReversed).not.toHaveBeenCalled();
  });

  it("uses the typed conflict copy for a repeated reversal", async () => {
    mockBackend(() => ({
      status: 409,
      json: {
        error: {
          code: 409,
          reason: "consumption_already_reversed",
          message: "that consumption has already been reversed",
        },
      },
    }));
    renderDialog();
    fireEvent.change(screen.getByTestId("reverse-use-reason"), {
      target: { value: "double click" },
    });
    fireEvent.click(screen.getByTestId("reverse-use-confirm"));

    const error = await screen.findByTestId("reverse-use-error");
    expect(error.textContent).toContain("already been reversed");
    expect(error.textContent).not.toContain("that consumption has already been reversed");
  });
});
