// TicketCustomFields — definitions belong to a board.
//
// Purpose: the Details pane stays mounted across a board change, so a read
// that fails for the new board must not leave the previous board's fields on
// screen (a user would edit the wrong definitions) and must surface the error.
import { beforeEach, describe, expect, it } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { TicketCustomFields } from "../../components/ticket-custom-fields";
import { MockApi } from "../helpers/mock-api";

const DEF_A = {
  id: "11111111-1111-4111-8111-111111111111",
  org_id: "22222222-2222-4222-8222-222222222222",
  board_id: "board-a",
  entity: "ticket",
  kind: "text",
  name: "Serial number",
  options: [],
  required: false,
  sort_order: 0,
};

beforeEach(() => {
  window.localStorage.clear();
});

describe("TicketCustomFields board switch", () => {
  it("drops board A's definitions and shows the error when board B has no body", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/boards/board-a/fields", () => ({ json: [DEF_A] }));
    mock.on("GET", "/api/v1/boards/board-b/fields", () => ({
      status: 500,
      bodyless: true,
    }));
    mock.install();

    const { rerender } = render(
      <TicketCustomFields
        ticketId="ticket-1"
        boardId="board-a"
        values={[]}
        onChanged={() => {}}
      />,
    );
    await screen.findByText(/Serial number/);

    rerender(
      <TicketCustomFields
        ticketId="ticket-1"
        boardId="board-b"
        values={[]}
        onChanged={() => {}}
      />,
    );

    await screen.findByRole("alert");
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Could not load this board's custom fields.",
    );
    expect(screen.queryByText(/Serial number/)).not.toBeInTheDocument();
    expect(mock.callsTo("GET", "/api/v1/boards/board-b/fields")).toHaveLength(1);
  });

  it("finishes loading with no fields and no error when the board answers an empty list", async () => {
    const mock = new MockApi();
    let releaseRead: (() => void) | null = null;
    mock.on("GET", "/api/v1/boards/board-b/fields", () => {
      return new Promise((resolve) => {
        releaseRead = () => resolve({ json: [] });
      });
    });
    mock.install();

    const { container } = render(
      <TicketCustomFields
        ticketId="ticket-1"
        boardId="board-b"
        values={[]}
        onChanged={() => {}}
      />,
    );
    await waitFor(() => {
      expect(releaseRead).not.toBeNull();
    });
    expect(screen.getByRole("status")).toBeInTheDocument();

    await act(async () => {
      releaseRead?.();
    });

    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(container).toBeEmptyDOMElement();
    expect(mock.callsTo("GET", "/api/v1/boards/board-b/fields")).toHaveLength(1);
  });

  it("ignores an earlier visit's response when the board returns to the same id", async () => {
    const DEF_STALE = {
      ...DEF_A,
      id: "33333333-3333-4333-8333-333333333333",
      name: "Stale field",
    };
    const mock = new MockApi();
    let releaseFirstRead: (() => void) | null = null;
    let aReads = 0;
    mock.on("GET", "/api/v1/boards/board-a/fields", () => {
      aReads += 1;
      if (aReads === 1) {
        return new Promise((resolve) => {
          releaseFirstRead = () => resolve({ json: [DEF_STALE] });
        });
      }
      return { json: [DEF_A] };
    });
    mock.on("GET", "/api/v1/boards/board-b/fields", () => ({ json: [] }));
    mock.install();

    const user = userEvent.setup();
    const { rerender } = render(
      <TicketCustomFields
        ticketId="ticket-1"
        boardId="board-a"
        values={[]}
        onChanged={() => {}}
      />,
    );
    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/boards/board-a/fields")).toHaveLength(1);
    });

    // A -> B while A's first read is still in flight, then back to A: a new
    // visit whose read completes and seeds the pane.
    rerender(
      <TicketCustomFields
        ticketId="ticket-1"
        boardId="board-b"
        values={[]}
        onChanged={() => {}}
      />,
    );
    rerender(
      <TicketCustomFields
        ticketId="ticket-1"
        boardId="board-a"
        values={[]}
        onChanged={() => {}}
      />,
    );
    await screen.findByText(/Serial number/);

    const input = screen.getByLabelText("Serial number");
    await user.type(input, "draft-42");
    expect(input).toHaveValue("draft-42");

    // The first visit's A response lands now: same board id, earlier visit.
    await act(async () => {
      releaseFirstRead?.();
    });

    expect(screen.getByDisplayValue("draft-42")).toBeInTheDocument();
    expect(screen.queryByText(/Stale field/)).not.toBeInTheDocument();
    expect(mock.callsTo("GET", "/api/v1/boards/board-a/fields")).toHaveLength(2);
  });
});
