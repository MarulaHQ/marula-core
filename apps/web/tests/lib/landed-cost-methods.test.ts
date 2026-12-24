import { describe, expect, it } from "vitest";
import { costMethodState } from "../../lib/landed-cost-methods";
import type { CostMethodDetailInput } from "../../lib/landed-cost-methods";

const line = (id: string, description: string) => ({ id, description });

describe("landed-cost method availability", () => {
  it("enables weight when every receipt line has one and shows the snapshot unit", () => {
    const state = costMethodState(
      {
        effective_weight_unit: "kg",
        lines: [line("l1", "Cable"), line("l2", "Panel")],
        receipts: [
          {
            id: "r1",
            lines: [
              { po_line_id: "l1", stock_unit: "each", weight: { unit: "kg" } },
              { po_line_id: "l2", stock_unit: "each", weight: { unit: "kg" } },
            ],
          },
        ],
      },
      "r1",
    );
    expect(state.weightReady).toBe(true);
    expect(state.weightUnitLabel).toBe("kg");
    expect(state.quantityReady).toBe(true);
    expect(state.quantityReason).toBe("");
  });

  it("names the line and the effective unit when weight is missing", () => {
    const state = costMethodState(
      {
        effective_weight_unit: "lb",
        lines: [line("l1", "Cable"), line("l2", "Unweighed widget")],
        receipts: [
          {
            id: "r1",
            lines: [
              { po_line_id: "l1", stock_unit: "each", weight: { unit: "lb" } },
              { po_line_id: "l2", stock_unit: "each", weight: null },
            ],
          },
        ],
      },
      "r1",
    );
    expect(state.weightReady).toBe(false);
    expect(state.weightReason).toContain("Unweighed widget");
    expect(state.weightReason).toContain("lb");
  });

  it("refuses mixed stock units and missing units for quantity splits", () => {
    const mixed = costMethodState(
      {
        effective_weight_unit: "g",
        lines: [line("l1", "Each line"), line("l2", "Box line")],
        receipts: [
          {
            id: "r1",
            lines: [
              { po_line_id: "l1", stock_unit: "each", weight: { unit: "g" } },
              { po_line_id: "l2", stock_unit: "box", weight: { unit: "g" } },
            ],
          },
        ],
      },
      "r1",
    );
    expect(mixed.quantityReady).toBe(false);
    expect(mixed.quantityReason).toContain("each");
    expect(mixed.quantityReason).toContain("box");

    const missing = costMethodState(
      {
        effective_weight_unit: "g",
        lines: [line("l1", "Catalog-only line")],
        receipts: [
          {
            id: "r1",
            lines: [{ po_line_id: "l1", stock_unit: null, weight: { unit: "g" } }],
          },
        ],
      },
      "r1",
    );
    expect(missing.quantityReady).toBe(false);
    expect(missing.quantityReason).toContain("no stock item unit");
    expect(missing.weightUnitLabel).toBe("g");

    const mixedUnits = costMethodState(
      {
        effective_weight_unit: "g",
        lines: [line("l1", "Cable"), line("l2", "Monitor")],
        receipts: [
          {
            id: "r1",
            lines: [
              { po_line_id: "l1", stock_unit: "each", weight: { unit: "lb" } },
              { po_line_id: "l2", stock_unit: "each", weight: { unit: "kg" } },
            ],
          },
        ],
      },
      "r1",
    );
    expect(mixedUnits.weightReady).toBe(true);
    expect(mixedUnits.weightUnitLabel).toBe("mixed receipt units");
  });

  it("names the missing line's snapshot unit even after the order unit changes", () => {
    const state = costMethodState(
      {
        effective_weight_unit: "kg",
        lines: [line("l1", "Cable"), line("l2", "Unweighed widget")],
        receipts: [
          {
            id: "r1",
            lines: [
              { po_line_id: "l1", stock_unit: "each", weight: { unit: "kg" } },
              { po_line_id: "l2", stock_unit: "each", weight: null, weight_unit: "lb" },
            ],
          },
        ],
      },
      "r1",
    );
    expect(state.weightReady).toBe(false);
    expect(state.weightReason).toContain("Unweighed widget");
    expect(state.weightReason).toContain("lb");
    expect(state.weightReason).not.toContain("kg");
  });

  it("refuses both methods with a reason for null, unknown or empty inputs", () => {
    const detail: CostMethodDetailInput = {
      effective_weight_unit: "g",
      lines: [line("l1", "Cable")],
      receipts: [
        {
          id: "r1",
          lines: [{ po_line_id: "l1", stock_unit: "each", weight: { unit: "g" } }],
        },
      ],
    };
    const cases: [CostMethodDetailInput | null, string | null][] = [
      [null, "r1"],
      [detail, null],
      [detail, "missing"],
      [{ ...detail, receipts: [{ id: "r1", lines: [] }] }, "r1"],
    ];
    for (const [input, receiptId] of cases) {
      const state = costMethodState(input, receiptId);
      expect(state.quantityReady).toBe(false);
      expect(state.weightReady).toBe(false);
      expect(state.quantityReason).not.toBe("");
      expect(state.weightReason).not.toBe("");
    }
  });
});
