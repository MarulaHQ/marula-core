import { describe, expect, it } from "vitest";
import { movementLabel, reversalBlockedLabel } from "../../lib/stock-format";

describe("stock-format — correction labels", () => {
  it("names the reversal and credit-restock movements", () => {
    expect(movementLabel("consume_reverse")).toBe("Use reversed");
    expect(movementLabel("credit_restock")).toBe("Restocked by credit");
  });

  it("shows no blocked label when the use can be reversed", () => {
    expect(reversalBlockedLabel({ kind: "consume", can_reverse: true })).toBeNull();
    expect(reversalBlockedLabel({ kind: "receive", can_reverse: false })).toBeNull();
  });

  it("explains reversed, credited and invoiced uses", () => {
    expect(
      reversalBlockedLabel({
        kind: "consume",
        can_reverse: false,
        reversed_by_movement_id: "00000000-0000-4000-8000-000000000091",
      }),
    ).toBe("Reversed");
    expect(
      reversalBlockedLabel({
        kind: "consume",
        can_reverse: false,
        cost_line_credited: true,
      }),
    ).toBe("Credited — disposed");
    expect(
      reversalBlockedLabel({
        kind: "consume",
        can_reverse: false,
        cost_line_invoiced: true,
      }),
    ).toBe("Invoiced — issue a credit note");
  });
});
