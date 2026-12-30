// Unit tests for the report builder's client-side validation mirror: a
// non-additive column such as row-grain margin must never be offered or
// accepted for sum/avg, matching the server's ReportSpec validation.
import { describe, expect, it } from "vitest";
import { aggAccepts, draftProblem, emptyDraft } from "../../lib/report-builder";

const PROFITABILITY_VIEW = {
  view: "profitability_daily" as const,
  columns: [
    { name: "org_id", value_type: "uuid", additive: true },
    { name: "revenue_base_minor", value_type: "int", additive: true },
    { name: "margin_base_minor", value_type: "int", additive: false },
  ],
  filterable: [],
};

describe("report builder additive validation", () => {
  it("rejects sum/avg on non-additive int columns but keeps count/min/max", () => {
    expect(aggAccepts("sum", "int", true)).toBe(true);
    expect(aggAccepts("avg", "int", true)).toBe(true);
    expect(aggAccepts("sum", "int", false)).toBe(false);
    expect(aggAccepts("avg", "int", false)).toBe(false);
    expect(aggAccepts("min", "int", false)).toBe(true);
    expect(aggAccepts("max", "int", false)).toBe(true);
    expect(aggAccepts("count", "int", false)).toBe(true);
  });

  it("reports the same problem draftToSpec would be refused for on margin", () => {
    const draft = {
      ...emptyDraft("profitability_daily"),
      measures: [{ agg: "sum" as const, column: "margin_base_minor" }],
    };
    expect(draftProblem(draft, PROFITABILITY_VIEW as never)).toBe(
      "Sum does not apply to margin_base_minor.",
    );

    const ok = {
      ...draft,
      measures: [{ agg: "sum" as const, column: "revenue_base_minor" }],
    };
    expect(draftProblem(ok, PROFITABILITY_VIEW as never)).toBeNull();
  });
});
