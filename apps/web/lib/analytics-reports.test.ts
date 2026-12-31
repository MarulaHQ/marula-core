import { describe, expect, it } from "vitest";

import {
  AnalyticsRequestError,
  DEFAULT_PROFITABILITY_FILTERS,
  analyticsErrorMessage,
  availabilityWarningLabel,
  churnCohortQueryParams,
  cohortPeriodColumnLabel,
  currencyExponent,
  dateRangeProblem,
  formatBucketLabel,
  formatCohortLabel,
  formatMinorAmount,
  formatMinutes,
  formatMonthLabel,
  formatPercent,
  formatQuarterLabel,
  maxPeriodsProblem,
  monthRangeProblem,
  mrrVarianceQueryParams,
  movementLabel,
  profitabilityFactScopeQuery,
  profitabilityQueryParams,
  toQueryString,
  utilizationEntriesQueryParams,
  utilizationPeriodTotals,
  utilizationQueryParams,
  type ProfitabilityFilters,
  type ProfitabilityRow,
  type UtilizationRow,
} from "./analytics-reports";

describe("analytics query serialization", () => {
  it("keeps false and drops blank/undefined values", () => {
    expect(
      toQueryString({
        from: "2026-01-01",
        to: "",
        billable: false,
        limit: 200,
        team_id: undefined,
      }),
    ).toBe("?from=2026-01-01&billable=false&limit=200");
  });

  it("returns an empty string when nothing is set", () => {
    expect(toQueryString({ from: "", to: undefined })).toBe("");
  });
});

describe("filter query builders", () => {
  it("builds utilization params with optional filters omitted", () => {
    const query = utilizationQueryParams({
      from: "2026-02-01",
      to: "",
      bucket: "week",
      group_by: "team",
      user_id: "",
      team_id: "team-1",
      client_id: "",
      service_type: "",
      billable: "false",
    });
    expect(query).toEqual({
      from: "2026-02-01",
      bucket: "week",
      group_by: "team",
      team_id: "team-1",
      billable: false,
    });
  });

  it("never sends group_by/team to the entries drill-down", () => {
    const query = utilizationEntriesQueryParams(
      {
        from: "",
        to: "2026-02-28",
        bucket: "month",
        group_by: "user",
        user_id: "user-1",
        team_id: "team-1",
        client_id: "client-1",
        service_type: "remote",
        billable: "true",
      },
      50,
    );
    expect(query).toEqual({
      to: "2026-02-28",
      user_id: "user-1",
      client_id: "client-1",
      service_type: "remote",
      billable: true,
      limit: 50,
    });
  });

  it("trims currency and contract type on MRR variance params", () => {
    expect(
      mrrVarianceQueryParams({
        from: "",
        to: "2026-03-31",
        client_id: "client-1",
        currency: " usd ",
        contract_type: " recurring ",
      }),
    ).toEqual({
      to: "2026-03-31",
      client_id: "client-1",
      currency: "usd",
      contract_type: "recurring",
    });
  });

  it("builds profitability params with sort and direction", () => {
    expect(
      profitabilityQueryParams({
        ...DEFAULT_PROFITABILITY_FILTERS,
        from: "2026-01-01",
        group_by: "contract",
        sort: "margin_base_minor",
        direction: "desc",
        service_type: " remote-support ",
      }),
    ).toEqual({
      from: "2026-01-01",
      group_by: "contract",
      sort: "margin_base_minor",
      direction: "desc",
      service_type: "remote-support",
    });
  });

  it("builds churn params and omits an unparseable max_periods", () => {
    expect(
      churnCohortQueryParams({
        from: "",
        to: "",
        cohort_grain: "quarter",
        max_periods: "6",
      }),
    ).toEqual({ cohort_grain: "quarter", max_periods: 6 });
    expect(
      churnCohortQueryParams({
        from: "",
        to: "",
        cohort_grain: "month",
        max_periods: "",
      }),
    ).toEqual({ cohort_grain: "month" });
  });
});

describe("validation helpers", () => {
  it("flags an inverted date range only when both dates are present", () => {
    expect(dateRangeProblem("2026-02-01", "2026-01-01")).not.toBeNull();
    expect(dateRangeProblem("2026-01-01", "2026-02-01")).toBeNull();
    expect(dateRangeProblem("", "2026-01-01")).toBeNull();
  });

  it("compares month-bucketed bounds by month, not day", () => {
    expect(monthRangeProblem("2026-03-15", "2026-03-01")).toBeNull();
    expect(monthRangeProblem("2026-04-01", "2026-03-31")).not.toBeNull();
    expect(monthRangeProblem("", "2026-03-31")).toBeNull();
  });

  it("accepts max_periods 1..24 only", () => {
    expect(maxPeriodsProblem("1")).toBeNull();
    expect(maxPeriodsProblem("24")).toBeNull();
    expect(maxPeriodsProblem("0")).not.toBeNull();
    expect(maxPeriodsProblem("25")).not.toBeNull();
    expect(maxPeriodsProblem("")).not.toBeNull();
    expect(maxPeriodsProblem("2.5")).not.toBeNull();
  });
});

describe("formatting helpers", () => {
  it("formats months and quarters from date strings without timezone shifts", () => {
    expect(formatMonthLabel("2026-03-01")).toBe("Mar 2026");
    expect(formatQuarterLabel("2026-04-01")).toBe("Q2 2026");
    expect(formatQuarterLabel("2026-12-01")).toBe("Q4 2026");
    expect(formatBucketLabel("2026-03-01", "month")).toBe("Mar 2026");
    expect(formatBucketLabel("2026-03-02", "week")).toBe("Week of 2026-03-02");
    expect(formatCohortLabel("2026-07-01", "quarter")).toBe("Q3 2026");
    expect(cohortPeriodColumnLabel("month", 3)).toBe("M3");
    expect(cohortPeriodColumnLabel("quarter", 2)).toBe("Q2");
  });

  it("formats minutes, percent and missing values", () => {
    expect(formatMinutes(90)).toBe("1h 30m");
    expect(formatMinutes(null)).toBe("—");
    expect(formatPercent(100)).toBe("100%");
    expect(formatPercent(null)).toBe("—");
  });

  it("scales minor-unit amounts by the currency exponent", () => {
    expect(currencyExponent("USD")).toBe(2);
    expect(currencyExponent("jpy")).toBe(0);
    expect(currencyExponent("KWD")).toBe(3);
    expect(currencyExponent("RWF")).toBe(0);
    expect(currencyExponent(null)).toBe(2);
    expect(formatMinorAmount(10_000, "JPY")).toContain("10,000");
    expect(formatMinorAmount(10_000, "JPY")).not.toContain("100.00");
    expect(formatMinorAmount(10_000, "RWF")).toContain("10,000");
    expect(formatMinorAmount(10_000, "RWF")).not.toContain("100.00");
    expect(formatMinorAmount(1_234, "KWD")).toContain("1.234");
    expect(formatMinorAmount(null, "USD")).toBe("—");
  });

  it("maps movement and availability codes to readable labels", () => {
    expect(movementLabel("churned")).toBe("Churned");
    expect(movementLabel("one_off")).toBe("one off");
    expect(availabilityWarningLabel("no_calendar")).toContain("No calendar");
    expect(availabilityWarningLabel("timezone_missing")).toContain("Time zone");
  });

  it("explains request errors from the friendly envelope", () => {
    const error = new AnalyticsRequestError("You don't have permission.", 403);
    expect(analyticsErrorMessage(error)).toBe("You don't have permission.");
  });
});

describe("aggregation helpers", () => {
  const rows: UtilizationRow[] = [
    {
      period: "2026-03-01",
      group_id: "u1",
      label: "Ada",
      expected_minutes: 480,
      logged_minutes: 300,
      billable_minutes: 240,
      non_billable_minutes: 60,
      utilization_pct: 50,
      entry_count: 3,
    },
    {
      period: "2026-03-01",
      group_id: "u2",
      label: "Ben",
      expected_minutes: 480,
      logged_minutes: 120,
      billable_minutes: 120,
      non_billable_minutes: 0,
      utilization_pct: 25,
      entry_count: 2,
    },
    {
      period: "2026-03-02",
      group_id: "u1",
      label: "Ada",
      expected_minutes: 480,
      logged_minutes: 60,
      billable_minutes: 60,
      non_billable_minutes: 0,
      utilization_pct: 12.5,
      entry_count: 1,
    },
  ];

  it("sums utilization rows into per-period totals sorted by period", () => {
    expect(utilizationPeriodTotals(rows)).toEqual([
      {
        period: "2026-03-01",
        loggedMinutes: 420,
        billableMinutes: 360,
        nonBillableMinutes: 60,
      },
      {
        period: "2026-03-02",
        loggedMinutes: 60,
        billableMinutes: 60,
        nonBillableMinutes: 0,
      },
    ]);
  });

  const row: ProfitabilityRow = {
    group_key: "client-1",
    group_id: "client-1",
    label: "Acme",
    revenue_base_minor: 100000,
    cost_base_minor: 60000,
    margin_base_minor: 40000,
    margin_pct: 40,
    unconverted_revenue_count: 0,
    unknown_cost_count: 0,
    costed_minutes: 600,
    uncosted_minutes: 0,
  };

  const baseFilters: ProfitabilityFilters = {
    from: "2026-01-01",
    to: "2026-03-31",
    group_by: "client",
    sort: "label",
    direction: "asc",
    client_id: "",
    contract_id: "",
    service_type: "remote-support",
  };

  it("scopes profitability facts to the clicked client and keeps panel filters", () => {
    expect(
      profitabilityFactScopeQuery(baseFilters, { groupBy: "client", row }, "revenue", 100),
    ).toEqual({
      from: "2026-01-01",
      to: "2026-03-31",
      service_type: "remote-support",
      client_id: "client-1",
      kind: "revenue",
      limit: 100,
    });
  });

  it("scopes service-type facts by group_key", () => {
    const serviceRow: ProfitabilityRow = {
      ...row,
      group_key: "remote-support",
      group_id: null,
      label: "remote-support",
    };
    expect(
      profitabilityFactScopeQuery(
        { ...baseFilters, group_by: "service_type", service_type: "" },
        { groupBy: "service_type", row: serviceRow },
        "",
        200,
      ),
    ).toEqual({
      from: "2026-01-01",
      to: "2026-03-31",
      service_type: "remote-support",
      limit: 200,
    });
  });

  it("builds an unscoped facts query for all groups", () => {
    expect(profitabilityFactScopeQuery(baseFilters, null, "cost")).toEqual({
      from: "2026-01-01",
      to: "2026-03-31",
      service_type: "remote-support",
      kind: "cost",
      limit: 200,
    });
  });
});
