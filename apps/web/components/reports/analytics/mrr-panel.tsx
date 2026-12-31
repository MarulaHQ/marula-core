"use client";

// issue 420 forecast-vs-actual MRR variance — month table with expected, actual,
// variance, collected and the movement breakdown behind each month.

import { Card, Table, Td, Th, Tr } from "@marula-core/ui";
import { useEffect, useState } from "react";
import {
  DEFAULT_MRR_FILTERS,
  analyticsErrorMessage,
  fetchMrrVariance,
  formatMinorAmount,
  formatMonthLabel,
  formatSignedMinorAmount,
  monthRangeProblem,
  movementLabel,
  type AnalyticsClientOption,
  type MrrVarianceFilters,
  type MrrVarianceMonth,
  type MrrVarianceReport,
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

export function MrrVariancePanel({
  clients,
  baseCurrency,
}: {
  clients: readonly AnalyticsClientOption[];
  baseCurrency: string | null;
}): React.JSX.Element {
  const [filters, setFilters] = useState<MrrVarianceFilters>(() => ({ ...DEFAULT_MRR_FILTERS }));
  const [report, setReport] = useState<MrrVarianceReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  const rangeProblem = monthRangeProblem(filters.from, filters.to);

  const update = (patch: Partial<MrrVarianceFilters>) => {
    setFilters((current) => ({ ...current, ...patch }));
  };

  useEffect(() => {
    if (monthRangeProblem(filters.from, filters.to) !== null) {
      setLoading(false);
      setError(null);
      setReport(null);
      return;
    }
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setReport(null);
    fetchMrrVariance(filters, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) {
          setError(analyticsErrorMessage(cause, "The MRR variance report could not be loaded."));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [filters, reload]);

  const resetFilters = () => {
    setFilters({ ...DEFAULT_MRR_FILTERS });
  };

  return (
    <div className="grid gap-4">
      <FilterCard
        label="MRR variance filters"
        onReset={resetFilters}
        note="Months are inclusive and aligned to the first of the month; with no dates the API returns the trailing 12 months (at most 36)."
      >
        <DateField
          id="mrr-from"
          label="From month"
          value={filters.from}
          onChange={(value) => update({ from: value })}
        />
        <DateField
          id="mrr-to"
          label="To month"
          value={filters.to}
          onChange={(value) => update({ to: value })}
        />
        <SelectField
          id="mrr-client"
          label="Client"
          value={filters.client_id}
          onChange={(value) => update({ client_id: value })}
          options={[
            { value: "", label: "All clients" },
            ...clients.map((client) => ({ value: client.id, label: client.name })),
          ]}
        />
        <TextField
          id="mrr-currency"
          label="Currency"
          value={filters.currency}
          onChange={(value) => update({ currency: value.toUpperCase() })}
          placeholder="All currencies"
          maxLength={3}
          hint="Three-letter ISO code, e.g. USD."
        />
        <TextField
          id="mrr-contract-type"
          label="Contract type"
          value={filters.contract_type}
          onChange={(value) => update({ contract_type: value })}
          placeholder="All contract types"
          hint="Exact contract type, e.g. recurring."
        />
      </FilterCard>

      {rangeProblem !== null ? <InlineAlert>{rangeProblem}</InlineAlert> : null}

      {rangeProblem === null && loading ? (
        <Card className="p-4">
          <LoadingPanel label="Loading MRR variance report" />
        </Card>
      ) : null}

      {rangeProblem === null && !loading && error !== null ? (
        <Card className="p-4">
          <ErrorPanel
            title="MRR variance report unavailable"
            message={error}
            onRetry={() => setReload((value) => value + 1)}
          />
        </Card>
      ) : null}

      {rangeProblem === null && !loading && error === null && report !== null ? (
        <>
          <MetricsGrid>
            <MetricCard
              label="Expected MRR"
              value={formatMinorAmount(report.summary.expected_base_minor, baseCurrency)}
              hint={
                report.summary.expected_unconverted_count > 0
                  ? `${report.summary.expected_unconverted_count} unconverted FX`
                  : "Effective-dated contract versions"
              }
            />
            <MetricCard
              label="Actual MRR"
              value={formatMinorAmount(report.summary.actual_base_minor, baseCurrency)}
              hint={
                report.summary.actual_unconverted_count > 0
                  ? `${report.summary.actual_unconverted_count} unconverted FX`
                  : "Invoiced recurring revenue"
              }
            />
            <MetricCard
              label="Variance"
              value={formatSignedMinorAmount(report.summary.variance_base_minor, baseCurrency)}
              hint={
                report.summary.variance_base_minor === null
                  ? "Unavailable while coverage or FX is incomplete"
                  : "Actual minus expected"
              }
            />
            <MetricCard
              label="Collected"
              value={formatMinorAmount(report.summary.collected_base_minor, baseCurrency)}
              hint={
                report.summary.collected_unconverted_count > 0
                  ? `${report.summary.collected_unconverted_count} unconverted FX`
                  : "Payments received"
              }
            />
          </MetricsGrid>

          <StatusNote title="Coverage and FX notes" items={report.warnings} />

          <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
            Window {formatMonthLabel(report.from)} to {formatMonthLabel(report.to)}
            {report.coverage_starts_on !== null
              ? ` · coverage starts ${formatMonthLabel(report.coverage_starts_on)}`
              : ""}
          </p>

          {report.rows.length === 0 ? (
            <Card className="p-4">
              <EmptyPanel
                title="No MRR months in this window"
                hint="Widen the month range or clear a client, currency or contract-type filter."
              />
            </Card>
          ) : (
            <TableFrame label="MRR variance by month">
              <Table className="m-insight-table">
                <thead>
                  <tr>
                    <Th sortable={false} resizable={false}>Month</Th>
                    <Th sortable={false} resizable={false} className="text-right">Expected</Th>
                    <Th sortable={false} resizable={false} className="text-right">Actual</Th>
                    <Th sortable={false} resizable={false} className="text-right">Variance</Th>
                    <Th sortable={false} resizable={false} className="text-right">Collected</Th>
                    <Th sortable={false} resizable={false}>Movements</Th>
                  </tr>
                </thead>
                <tbody>
                  {report.rows.map((row) => (
                    <MrrMonthRow
                      key={row.month}
                      row={row}
                      baseCurrency={baseCurrency}
                    />
                  ))}
                </tbody>
              </Table>
            </TableFrame>
          )}
        </>
      ) : null}
    </div>
  );
}

function MrrMonthRow({
  row,
  baseCurrency,
}: {
  row: MrrVarianceMonth;
  baseCurrency: string | null;
}): React.JSX.Element {
  const expectedNote = row.pre_coverage
    ? "Before coverage"
    : row.partial_coverage
      ? "Cutover month — partial"
      : row.expected_unconverted_count > 0
        ? `${row.expected_unconverted_count} unconverted`
        : null;
  const actualNote =
    row.actual_unconverted_count > 0
      ? `${row.actual_unconverted_count} unconverted`
      : null;
  return (
    <Tr>
      <Td className="whitespace-nowrap text-[13px] font-medium tabular-nums">
        {formatMonthLabel(row.month)}
      </Td>
      <Td className="text-right text-[13px] tabular-nums">
        <span className="block">{formatMinorAmount(row.expected_base_minor, baseCurrency)}</span>
        {expectedNote !== null ? (
          <span className="block text-[11px]" style={{ color: "var(--m-text-muted)" }}>
            {expectedNote}
          </span>
        ) : null}
      </Td>
      <Td className="text-right text-[13px] tabular-nums">
        <span className="block">{formatMinorAmount(row.actual_base_minor, baseCurrency)}</span>
        {actualNote !== null ? (
          <span className="block text-[11px]" style={{ color: "var(--m-text-muted)" }}>
            {actualNote}
          </span>
        ) : null}
      </Td>
      <Td className="text-right text-[13px] tabular-nums">
        {row.variance_base_minor === null ? (
          <span
            title="Unavailable while expected or actual FX is incomplete"
            style={{ color: "var(--m-text-muted)" }}
          >
            —
          </span>
        ) : (
          formatSignedMinorAmount(row.variance_base_minor, baseCurrency)
        )}
      </Td>
      <Td className="text-right text-[13px] tabular-nums">
        <span className="block">{formatMinorAmount(row.collected_base_minor, baseCurrency)}</span>
        {row.collected_unconverted_count > 0 ? (
          <span className="block text-[11px]" style={{ color: "var(--m-text-muted)" }}>
            {row.collected_unconverted_count} unconverted
          </span>
        ) : null}
      </Td>
      <Td className="text-[13px]">
        {row.movements.length === 0 ? (
          <span style={{ color: "var(--m-text-muted)" }}>—</span>
        ) : (
          <ul className="grid gap-1" style={{ margin: 0, paddingLeft: 0, listStyle: "none" }}>
            {row.movements.map((movement) => (
              <li
                key={movement.movement}
                className="flex flex-wrap items-center gap-1 text-[12px]"
              >
                <span className="font-medium">{movementLabel(movement.movement)}</span>
                <span className="tabular-nums">
                  {formatSignedMinorAmount(movement.base_minor, baseCurrency)}
                </span>
                <span style={{ color: "var(--m-text-muted)" }}>
                  {movement.count} {movement.count === 1 ? "change" : "changes"}
                  {movement.unconverted_count > 0
                    ? ` · ${movement.unconverted_count} unconverted`
                    : ""}
                </span>
              </li>
            ))}
          </ul>
        )}
      </Td>
    </Tr>
  );
}
