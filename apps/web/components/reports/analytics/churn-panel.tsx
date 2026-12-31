"use client";

// issue 422 churn cohorts — retention cohort matrix (client counts or revenue per
// period) plus the per-period lifecycle and revenue summary.

import {
  Card,
  Table,
  Td,
  Th,
  Tr,
} from "@marula-core/ui";
import { useEffect, useMemo, useState } from "react";
import { SurfaceTabs } from "../../insight/surface-tabs";
import {
  DEFAULT_CHURN_FILTERS,
  analyticsErrorMessage,
  cohortPeriodColumnLabel,
  fetchChurnCohorts,
  formatCohortLabel,
  formatMinorAmount,
  formatPercent,
  maxPeriodsProblem,
  monthRangeProblem,
  type ChurnCohortFilters,
  type ChurnCohortReport,
  type CohortCell,
} from "../../../lib/analytics-reports";
import {
  DateField,
  EmptyPanel,
  ErrorPanel,
  FilterCard,
  InlineAlert,
  LoadingPanel,
  MetricCard,
  MetricsGrid,
  SelectField,
  StatusNote,
  TableFrame,
  TextField,
} from "./shared";

const GRAIN_OPTIONS = [
  { value: "month", label: "Month" },
  { value: "quarter", label: "Quarter" },
] as const;

const STICKY_FIRST_COLUMN = {
  position: "sticky" as const,
  left: 0,
  background: "var(--m-surface)",
  zIndex: 1,
};

export function ChurnCohortsPanel({
  baseCurrency,
}: {
  baseCurrency: string | null;
}): React.JSX.Element {
  const [filters, setFilters] = useState<ChurnCohortFilters>(() => ({ ...DEFAULT_CHURN_FILTERS }));
  const [report, setReport] = useState<ChurnCohortReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const [matrixMode, setMatrixMode] = useState<"count" | "revenue">("count");

  const rangeProblem = monthRangeProblem(filters.from, filters.to);
  const periodsError = maxPeriodsProblem(filters.max_periods);
  const filterProblem = rangeProblem ?? periodsError;

  const update = (patch: Partial<ChurnCohortFilters>) => {
    setFilters((current) => ({ ...current, ...patch }));
  };

  useEffect(() => {
    if (
      monthRangeProblem(filters.from, filters.to) !== null ||
      maxPeriodsProblem(filters.max_periods) !== null
    ) {
      setLoading(false);
      setError(null);
      setReport(null);
      return;
    }
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setReport(null);
    fetchChurnCohorts(filters, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) {
          setError(analyticsErrorMessage(cause, "The churn cohort report could not be loaded."));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [filters, reload]);

  const columnCount = useMemo(() => {
    if (report === null) return 0;
    return report.cohorts.reduce(
      (max, cohort) =>
        cohort.cells.reduce((inner, cell) => Math.max(inner, cell.period_index + 1), max),
      0,
    );
  }, [report]);

  const resetFilters = () => {
    setFilters({ ...DEFAULT_CHURN_FILTERS });
  };

  return (
    <div className="grid gap-4">
      <FilterCard
        label="Churn cohort filters"
        onReset={resetFilters}
        note="Cell months are inclusive and aligned to the month; with no dates the API returns the trailing 12 months (at most 36)."
      >
        <DateField
          id="churn-from"
          label="From month"
          value={filters.from}
          onChange={(value) => update({ from: value })}
        />
        <DateField
          id="churn-to"
          label="To month"
          value={filters.to}
          onChange={(value) => update({ to: value })}
        />
        <SelectField
          id="churn-grain"
          label="Cohort grain"
          value={filters.cohort_grain}
          onChange={(value) => update({ cohort_grain: value as ChurnCohortFilters["cohort_grain"] })}
          options={GRAIN_OPTIONS}
        />
        <TextField
          id="churn-max-periods"
          label="Max periods"
          type="number"
          min={1}
          max={24}
          value={filters.max_periods}
          onChange={(value) => update({ max_periods: value })}
          hint="Columns after cohort start, 1–24."
          inputMode="numeric"
        />
      </FilterCard>

      {filterProblem !== null ? <InlineAlert>{filterProblem}</InlineAlert> : null}

      {filterProblem === null && loading ? (
        <Card className="p-4">
          <LoadingPanel label="Loading churn cohort report" />
        </Card>
      ) : null}

      {filterProblem === null && !loading && error !== null ? (
        <Card className="p-4">
          <ErrorPanel
            title="Churn cohort report unavailable"
            message={error}
            onRetry={() => setReload((value) => value + 1)}
          />
        </Card>
      ) : null}

      {filterProblem === null && !loading && error === null && report !== null ? (
        <>
          <MetricsGrid>
            <MetricCard
              label="Clients"
              value={String(report.summary.clients)}
              hint="In tracked cohorts"
            />
            <MetricCard
              label="New clients"
              value={String(report.summary.new_clients)}
              hint="In this window"
            />
            <MetricCard
              label="Churned clients"
              value={String(report.summary.churned_clients)}
              hint="In this window"
            />
            <MetricCard
              label="Active clients"
              value={String(report.summary.active_clients)}
              hint="Latest period"
            />
            <MetricCard
              label="Revenue"
              value={formatMinorAmount(report.summary.revenue_base_minor, baseCurrency)}
              hint={
                report.summary.unconverted_revenue_count > 0
                  ? `Latest period · ${report.summary.unconverted_revenue_count} unconverted`
                  : "Latest period"
              }
            />
          </MetricsGrid>

          <StatusNote title="Coverage and FX notes" items={report.warnings} />

          <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
            Window {report.from} to {report.to} · {report.cohort_grain} cohorts
            {report.revenue_coverage_starts_on !== null
              ? ` · revenue history starts ${report.revenue_coverage_starts_on}`
              : ""}
          </p>

          <Card className="grid gap-3 p-4">
            <div className="flex flex-wrap items-start justify-between gap-2">
              <div className="grid gap-1">
                <h2 className="text-[16px] font-semibold" style={{ color: "var(--m-text)" }}>
                  Retention cohort matrix
                </h2>
                <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                  {matrixMode === "count"
                    ? "Cells show retained clients with retention percent below. Columns are periods since cohort start."
                    : "Cells show retained MRR in the base currency, with churned MRR below when present."}
                </p>
              </div>
              <SurfaceTabs
                tabs={[
                  { id: "count", label: "Client counts" },
                  { id: "revenue", label: "Revenue" },
                ]}
                activeId={matrixMode}
                onChange={(id) => setMatrixMode(id as "count" | "revenue")}
                label="Cohort matrix measure"
              />
            </div>

            {report.cohorts.length === 0 || columnCount === 0 ? (
              <EmptyPanel
                title="No cohort cells"
                hint="No clients have cohort activity in this window."
              />
            ) : (
              <TableFrame label="Retention cohort matrix">
                <Table className="m-insight-table">
                  <thead>
                    <tr>
                      <Th
                        sortable={false}
                        resizable={false}
                        style={STICKY_FIRST_COLUMN}
                      >
                        Cohort
                      </Th>
                      <Th sortable={false} resizable={false} className="text-right">
                        Size
                      </Th>
                      {Array.from({ length: columnCount }, (_, index) => (
                        <Th
                          key={index}
                          sortable={false}
                          resizable={false}
                          className="text-right"
                        >
                          {cohortPeriodColumnLabel(report.cohort_grain, index)}
                        </Th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {report.cohorts.map((cohort) => {
                      const cells = new Map<number, CohortCell>(
                        cohort.cells.map((cell) => [cell.period_index, cell]),
                      );
                      return (
                        <Tr key={cohort.cohort}>
                          <Td
                            className="whitespace-nowrap text-[13px] font-medium"
                            style={STICKY_FIRST_COLUMN}
                          >
                            {formatCohortLabel(cohort.cohort, report.cohort_grain)}
                          </Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            {cohort.cohort_size}
                          </Td>
                          {Array.from({ length: columnCount }, (_, index) => {
                            const cell = cells.get(index);
                            if (cell === undefined) {
                              return (
                                <Td key={index} className="text-right text-[13px]">
                                  <span style={{ color: "var(--m-text-muted)" }}>—</span>
                                </Td>
                              );
                            }
                            const unconvertedFacts =
                              (cell.unconverted_revenue_count > 0
                                ? `${cell.unconverted_revenue_count} unconverted active revenue facts`
                                : "") +
                              (cell.inactive_unconverted_revenue_count > 0
                                ? `${cell.unconverted_revenue_count > 0 ? ", " : ""}${cell.inactive_unconverted_revenue_count} unconverted churned revenue facts`
                                : "");
                            const title =
                              `Retained ${cell.retained_clients}, churned ${cell.churned_clients}, retention ${formatPercent(cell.retention_pct)}` +
                              (unconvertedFacts !== "" ? `, ${unconvertedFacts}` : "");
                            if (matrixMode === "count") {
                              return (
                                <Td key={index} className="text-right" title={title}>
                                  <span className="block text-[13px] tabular-nums">
                                    {cell.retained_clients}
                                  </span>
                                  <span
                                    className="block text-[11px] tabular-nums"
                                    style={{ color: "var(--m-text-muted)" }}
                                  >
                                    {formatPercent(cell.retention_pct)}
                                  </span>
                                </Td>
                              );
                            }
                            return (
                              <Td key={index} className="text-right" title={title}>
                                <span className="block whitespace-nowrap text-[13px] tabular-nums">
                                  {formatMinorAmount(
                                    cell.revenue_retained_base_minor,
                                    baseCurrency,
                                  )}
                                </span>
                                {cell.revenue_churned_base_minor !== 0 ? (
                                  <span
                                    className="block whitespace-nowrap text-[11px] tabular-nums"
                                    style={{ color: "var(--m-text-muted)" }}
                                  >
                                    churned{" "}
                                    {formatMinorAmount(
                                      cell.revenue_churned_base_minor,
                                      baseCurrency,
                                    )}
                                  </span>
                                ) : null}
                              </Td>
                            );
                          })}
                        </Tr>
                      );
                    })}
                  </tbody>
                </Table>
              </TableFrame>
            )}
          </Card>

          <Card className="grid gap-3 p-4">
            <div className="grid gap-1">
              <h2 className="text-[16px] font-semibold" style={{ color: "var(--m-text)" }}>
                Period summary
              </h2>
              <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                New, churned and active clients per period with that period&apos;s recurring
                revenue.
              </p>
            </div>
            {report.periods.length === 0 ? (
              <EmptyPanel
                title="No periods in this window"
                hint="Widen the month range to see cohort periods."
              />
            ) : (
              <TableFrame label="Cohort period summary">
                <Table className="m-insight-table">
                  <thead>
                    <tr>
                      <Th sortable={false} resizable={false}>Period</Th>
                      <Th sortable={false} resizable={false} className="text-right">New</Th>
                      <Th sortable={false} resizable={false} className="text-right">Churned</Th>
                      <Th sortable={false} resizable={false} className="text-right">Active</Th>
                      <Th sortable={false} resizable={false} className="text-right">Revenue</Th>
                      <Th sortable={false} resizable={false} className="text-right">
                        Unconverted
                      </Th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.periods.map((period) => (
                      <Tr key={period.period}>
                        <Td className="whitespace-nowrap text-[13px] font-medium tabular-nums">
                          {formatCohortLabel(period.period, report.cohort_grain)}
                        </Td>
                        <Td className="text-right text-[13px] tabular-nums">
                          {period.new_clients}
                        </Td>
                        <Td className="text-right text-[13px] tabular-nums">
                          {period.churned_clients}
                        </Td>
                        <Td className="text-right text-[13px] tabular-nums">
                          {period.active_clients}
                        </Td>
                        <Td className="text-right text-[13px] tabular-nums">
                          {formatMinorAmount(period.revenue_base_minor, baseCurrency)}
                        </Td>
                        <Td
                          className="text-right text-[13px] tabular-nums"
                          title={
                            period.inactive_unconverted_revenue_count > 0
                              ? `${period.inactive_unconverted_revenue_count} unconverted churned revenue facts`
                              : undefined
                          }
                        >
                          {period.unconverted_revenue_count > 0
                            ? period.unconverted_revenue_count
                            : "—"}
                          {period.inactive_unconverted_revenue_count > 0 ? (
                            <span
                              className="block text-[11px]"
                              style={{ color: "var(--m-text-muted)" }}
                            >
                              +{period.inactive_unconverted_revenue_count} churned
                            </span>
                          ) : null}
                        </Td>
                      </Tr>
                    ))}
                  </tbody>
                </Table>
              </TableFrame>
            )}
          </Card>
        </>
      ) : null}
    </div>
  );
}
