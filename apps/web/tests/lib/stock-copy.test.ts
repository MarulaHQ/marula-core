import { describe, expect, it } from "vitest";
import { isNoStockedCostRefusal, NO_STOCKED_COST_COPY } from "../../lib/stock-copy";

const REFUSAL =
  "this item has no stocked cost; receive it with a unit cost or record the use as not billable";

describe("stock-copy — missing stocked cost refusal", () => {
  it("matches the refusal whether or not the reason was lifted", () => {
    expect(isNoStockedCostRefusal({ reason: "conflict", message: REFUSAL })).toBe(true);
    // openapi-fetch envelopes reach the write helper with only the message.
    expect(isNoStockedCostRefusal({ message: REFUSAL })).toBe(true);
  });

  it("does not claim an unrelated reason or message", () => {
    expect(isNoStockedCostRefusal({ reason: "validation_failed", message: REFUSAL })).toBe(false);
    expect(
      isNoStockedCostRefusal({ reason: "conflict", message: "insufficient stock" }),
    ).toBe(false);
    expect(isNoStockedCostRefusal({ reason: "conflict" })).toBe(false);
  });

  it("names both remedies and no refresh", () => {
    expect(NO_STOCKED_COST_COPY).toContain("stocked cost");
    expect(NO_STOCKED_COST_COPY).toContain("record the use as not billable");
    expect(NO_STOCKED_COST_COPY).not.toContain("Refresh");
  });
});
