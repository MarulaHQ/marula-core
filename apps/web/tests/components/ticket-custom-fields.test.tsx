// TicketCustomFields — definitions belong to a board.
//
// Purpose: the Details pane stays mounted across a board change, so a read
// that fails for the new board must not leave the previous board's fields on
// screen (a user would edit the wrong definitions) and must surface the error.
import { beforeEach, describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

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
});
