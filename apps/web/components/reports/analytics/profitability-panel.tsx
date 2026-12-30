"use client";

// issue 421 profitability — revenue, cost and margin by client, contract or service
// type, with a per-group drill-down into the underlying revenue and cost facts.

import {
  Badge,
  Button,
  Card,
  Table,
  Td,
  Th,
  Tr,
} from "@marula-core/ui";
import { useEffect, useMemo, useState } from "react";
import {
  DEFAULT_PROFITABILITY_FILTERS,
  analyticsErrorMessage,
  dateRangeProblem,
  fetchProfitability,
  fetchProfitabilityFacts,
  formatMinutes,
  formatMinorAmount,
  formatPercent,
  profitGroupLabel,
  profitabilityFactScopeQuery,
  type AnalyticsClientOption,
  type AnalyticsContractOption,
  type AnalyticsServiceTypeOption,
  type ProfitabilityFactsReport,
  type ProfitabilityFilters,
  type ProfitabilityGroupBy,
  type ProfitabilityRow,
  type ProfitabilitySort,
  type ProfitabilityReport,
  type SortDirection,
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
  ServiceTypeField,
  StatusNote,
  TableFrame,
} from "./shared";

const GROUP_OPTIONS = [
  { value: "client", label: "Client" },
  { value: "contract", label: "Contract" },
  { value: "service_type", label: "Service type" },
] as const;

const SORT_OPTIONS = [
  { value: "label", label: "Name" },
  { value: "revenue_base_minor", label: "Revenue" },
  { value: "cost_base_minor", label: "Cost" },
  { value: "margin_base_minor", label: "Margin" },
  { value: "costed_minutes", label: "Costed minutes" },
  { value: "uncosted_minutes", label: "Uncosted minutes" },
] as const;

const DIRECTION_OPTIONS = [
  { value: "asc", label: "Ascending" },
  { value: "desc", label: "Descending" },
] as const;

interface FactSelection {
  label: string;
  row: ProfitabilityRow | null;
}

export function ProfitabilityPanel({
  clients,
  contracts,
  serviceTypes,
  baseCurrency,
}: {
  clients: readonly AnalyticsClientOption[];
  contracts: readonly AnalyticsContractOption[];
  serviceTypes: readonly AnalyticsServiceTypeOption[];
  baseCurrency: string | null;
}): React.JSX.Element {
  const [filters, setFilters] = useState<ProfitabilityFilters>(() => ({
    ...DEFAULT_PROFITABILITY_FILTERS,
  }));
  const [report, setReport] = useState<ProfitabilityReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const [selection, setSelection] = useState<FactSelection | null>(null);

  const rangeProblem = dateRangeProblem(filters.from, filters.to);

  const update = (patch: Partial<ProfitabilityFilters>) => {
    setFilters((current) => ({ ...current, ...patch }));
    setSelection(null);
  };

  const visibleContracts = useMemo(
    () =>
      filters.client_id === ""
        ? contracts
        : contracts.filter((contract) => contract.client_id === filters.client_id),
    [contracts, filters.client_id],
  );

  useEffect(() => {
    if (dateRangeProblem(filters.from, filters.to) !== null) {
      setLoading(false);
      setError(null);
      setReport(null);
      return;
    }
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setReport(null);
    fetchProfitability(filters, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) {
          setError(analyticsErrorMessage(cause, "The profitability report could not be loaded."));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [filters, reload]);

  const resetFilters = () => {
    setFilters({ ...DEFAULT_PROFITABILITY_FILTERS });
    setSelection(null);
  };

  return (
    <div className="grid gap-4">
      <FilterCard
        label="Profitability filters"
        onReset={resetFilters}
        note="Dates are inclusive UTC days; with no dates the API returns the trailing 30 days. Margin is withheld for a group with unconverted revenue or unknown cost."
      >
        <DateField
          id="profit-from"
          label="From"
          value={filters.from}
          onChange={(value) => update({ from: value })}
        />
        <DateField
          id="profit-to"
          label="To"
          value={filters.to}
          onChange={(value) => update({ to: value })}
        />
        <SelectField
          id="profit-group"
          label="Group by"
          value={filters.group_by}
          onChange={(value) => update({ group_by: value as ProfitabilityGroupBy })}
          options={GROUP_OPTIONS}
        />
        <SelectField
          id="profit-sort"
          label="Sort by"
          value={filters.sort}
          onChange={(value) => update({ sort: value as ProfitabilitySort })}
          options={SORT_OPTIONS}
        />
        <SelectField
          id="profit-direction"
          label="Direction"
          value={filters.direction}
          onChange={(value) => update({ direction: value as SortDirection })}
          options={DIRECTION_OPTIONS}
        />
        <SelectField
          id="profit-client"
          label="Client"
          value={filters.client_id}
          onChange={(value) => update({ client_id: value, contract_id: "" })}
          options={[
            { value: "", label: "All clients" },
            ...clients.map((client) => ({ value: client.id, label: client.name })),
          ]}
        />
        <SelectField
          id="profit-contract"
          label="Contract"
          value={filters.contract_id}
          onChange={(value) => update({ contract_id: value })}
          options={[
            { value: "", label: "All contracts" },
            ...visibleContracts.map((contract) => ({
              value: contract.id,
              label: `${contract.number} · ${contract.name}`,
            })),
          ]}
        />
        <ServiceTypeField
          id="profit-service"
          label="Service type"
          value={filters.service_type}
          onChange={(value) => update({ service_type: value })}
          serviceTypes={serviceTypes}
        />
      </FilterCard>

      {rangeProblem !== null ? <InlineAlert>{rangeProblem}</InlineAlert> : null}

      {rangeProblem === null && loading ? (
        <Card className="p-4">
          <LoadingPanel label="Loading profitability report" />
        </Card>
      ) : null}

      {rangeProblem === null && !loading && error !== null ? (
        <Card className="p-4">
          <ErrorPanel
            title="Profitability report unavailable"
            message={error}
            onRetry={() => setReload((value) => value + 1)}
          />
        </Card>
      ) : null}

      {rangeProblem === null && !loading && error === null && report !== null ? (
        <>
          <MetricsGrid>
            <MetricCard
              label="Revenue"
              value={formatMinorAmount(report.summary.revenue_base_minor, baseCurrency)}
              hint={
                report.summary.unconverted_revenue_count > 0
                  ? `${report.summary.unconverted_revenue_count} unconverted revenue rows`
                  : "Base currency"
              }
            />
            <MetricCard
              label="Cost"
              value={formatMinorAmount(report.summary.cost_base_minor, baseCurrency)}
              hint={
                report.summary.unknown_cost_count > 0
                  ? `${report.summary.unknown_cost_count} unknown-cost rows`
                  : "Labour, expenses and cost lines"
              }
            />
            <MetricCard
              label="Margin"
              value={formatMinorAmount(report.summary.margin_base_minor, baseCurrency)}
              hint={
                report.summary.margin_base_minor === null
                  ? "Withheld while revenue or cost is incomplete"
                  : "Revenue minus cost"
              }
            />
            <MetricCard
              label="Margin %"
              value={formatPercent(report.summary.margin_pct)}
              hint="Margin / revenue"
            />
            <MetricCard
              label="Groups"
              value={String(report.summary.groups)}
              hint={`By ${profitGroupLabel(report.group_by)}`}
            />
            <MetricCard
              label="Costed"
              value={formatMinutes(report.summary.costed_minutes)}
              hint="Minutes with a resolved cost rate"
            />
            <MetricCard
              label="Uncosted"
              value={formatMinutes(report.summary.uncosted_minutes)}
              hint="Minutes without a cost rate"
            />
          </MetricsGrid>

          <StatusNote title="Coverage and cost notes" items={report.warnings} />

          <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
            Window {report.from} to {report.to} · grouped by {profitGroupLabel(report.group_by)}
            {report.rows.length < report.summary.groups
              ? ` · showing ${report.rows.length} of ${report.summary.groups} groups; narrow the filters to see the rest`
              : ""}
          </p>

          {report.rows.length === 0 ? (
            <Card className="p-4">
              <EmptyPanel
                title="No profitability rows"
                hint="No revenue or cost facts match these filters in this window."
              />
            </Card>
          ) : (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <h2 className="text-[16px] font-semibold" style={{ color: "var(--m-text)" }}>
                  Profitability by {profitGroupLabel(report.group_by)}
                </h2>
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => setSelection({ label: "All groups", row: null })}
                >
                  View all facts
                </Button>
              </div>
              <TableFrame label="Profitability rows">
                <Table className="m-insight-table">
                  <thead>
                    <tr>
                      <Th sortable={false} resizable={false}>Group</Th>
                      <Th sortable={false} resizable={false} className="text-right">Revenue</Th>
                      <Th sortable={false} resizable={false} className="text-right">Cost</Th>
                      <Th sortable={false} resizable={false} className="text-right">Margin</Th>
                      <Th sortable={false} resizable={false} className="text-right">Margin %</Th>
                      <Th sortable={false} resizable={false} className="text-right">Costed</Th>
                      <Th sortable={false} resizable={false} className="text-right">Uncosted</Th>
                      <Th sortable={false} resizable={false} className="text-right">Facts</Th>
                    </tr>
                  </thead>
                  <tbody>
                    {report.rows.map((row) => {
                      const withheld = row.margin_base_minor === null;
                      const canScope =
                        report.group_by === "service_type"
                          ? row.group_key !== ""
                          : row.group_id !== null;
                      const reasons: string[] = [];
                      if (row.unconverted_revenue_count > 0) {
                        reasons.push(`${row.unconverted_revenue_count} unconverted revenue`);
                      }
                      if (row.unknown_cost_count > 0) {
                        reasons.push(`${row.unknown_cost_count} unknown cost`);
                      }
                      return (
                        <Tr key={row.group_key}>
                          <Td className="text-[13px] font-medium">{row.label}</Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            {formatMinorAmount(row.revenue_base_minor, baseCurrency)}
                          </Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            {formatMinorAmount(row.cost_base_minor, baseCurrency)}
                          </Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            <span className="block">
                              {formatMinorAmount(row.margin_base_minor, baseCurrency)}
                            </span>
                            {withheld ? (
                              <span
                                className="block text-[11px]"
                                style={{ color: "var(--m-text-muted)" }}
                              >
                                {reasons.length > 0 ? reasons.join(" · ") : "withheld"}
                              </span>
                            ) : null}
                          </Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            {formatPercent(row.margin_pct)}
                          </Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            {formatMinutes(row.costed_minutes)}
                          </Td>
                          <Td className="text-right text-[13px] tabular-nums">
                            {formatMinutes(row.uncosted_minutes)}
                          </Td>
                          <Td className="text-right">
                            <Button
                              variant="ghost"
                              size="sm"
                              disabled={!canScope}
                              title={
                                canScope
                                  ? undefined
                                  : "This group has no id the facts filter can narrow to; use View all facts."
                              }
                              aria-label={`View facts for ${row.label}`}
                              onClick={() => setSelection({ label: row.label, row })}
                            >
                              Facts
                            </Button>
                          </Td>
                        </Tr>
                      );
                    })}
                  </tbody>
                </Table>
              </TableFrame>
            </>
          )}

          {selection !== null ? (
            <ProfitabilityFacts
              filters={filters}
              label={selection.label}
              row={selection.row}
              baseCurrency={baseCurrency}
              onClose={() => setSelection(null)}
            />
          ) : null}
        </>
      ) : null}
    </div>
  );
}

function ProfitabilityFacts({
  filters,
  label,
  row,
  baseCurrency,
  onClose,
}: {
  filters: ProfitabilityFilters;
  label: string;
  row: ProfitabilityRow | null;
  baseCurrency: string | null;
  onClose: () => void;
}): React.JSX.Element {
  const [kind, setKind] = useState<"" | "revenue" | "cost">("");
  const [report, setReport] = useState<ProfitabilityFactsReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setReport(null);
    const query = profitabilityFactScopeQuery(
      filters,
      row === null ? null : { groupBy: filters.group_by, row },
      kind,
      200,
    );
    fetchProfitabilityFacts(query, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) {
          setError(analyticsErrorMessage(cause, "Profitability facts could not be loaded."));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [filters, row, kind, reload]);

  return (
    <Card className="grid gap-3 p-4">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="grid gap-1">
          <h2 className="text-[16px] font-semibold" style={{ color: "var(--m-text)" }}>
            Facts — {label}
          </h2>
          <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
            Revenue and cost facts in the current window and filters.
          </p>
        </div>
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close facts
        </Button>
      </div>

      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <SelectField
          id="profit-facts-kind"
          label="Fact kind"
          value={kind}
          onChange={(value) => setKind(value as "" | "revenue" | "cost")}
          options={[
            { value: "", label: "Revenue and cost" },
            { value: "revenue", label: "Revenue only" },
            { value: "cost", label: "Cost only" },
          ]}
        />
      </div>

      {loading ? <LoadingPanel label="Loading profitability facts" /> : null}
      {!loading && error !== null ? (
        <ErrorPanel
          title="Profitability facts unavailable"
          message={error}
          onRetry={() => setReload((value) => value + 1)}
        />
      ) : null}
      {!loading && error === null && report !== null ? (
        <>
          {report.truncated ? (
            <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
              Showing the first {report.rows.length} facts. Narrow the filters or choose one fact
              kind to see more.
            </p>
          ) : null}
          {report.rows.length === 0 ? (
            <EmptyPanel
              title="No facts"
              hint="No revenue or cost facts match this group and filter set."
            />
          ) : (
            <TableFrame label={`Profitability facts for ${label}`}>
              <Table className="m-insight-table">
                <thead>
                  <tr>
                    <Th sortable={false} resizable={false}>Date</Th>
                    <Th sortable={false} resizable={false}>Type</Th>
                    <Th sortable={false} resizable={false}>Client</Th>
                    <Th sortable={false} resizable={false}>Contract</Th>
                    <Th sortable={false} resizable={false}>Service</Th>
                    <Th sortable={false} resizable={false} className="text-right">Original</Th>
                    <Th sortable={false} resizable={false} className="text-right">Base</Th>
                    <Th sortable={false} resizable={false}>Status</Th>
                    <Th sortable={false} resizable={false}>Detail</Th>
                  </tr>
                </thead>
                <tbody>
                  {report.rows.map((fact) => {
                    const healthy =
                      fact.fx_status !== "unconverted" &&
                      (fact.cost_status === null || fact.cost_status === "costed");
                    const statusText =
                      fact.cost_status !== null
                        ? `${fact.fx_status.replace(/_/g, " ")} · ${fact.cost_status.replace(/_/g, " ")}`
                        : fact.fx_status.replace(/_/g, " ");
                    return (
                      <Tr key={`${fact.fact_type}-${fact.fact_id}`}>
                        <Td className="whitespace-nowrap text-[13px] tabular-nums">
                          {fact.occurred_on}
                        </Td>
                        <Td className="text-[13px]">
                          <span className="flex flex-wrap items-center gap-1">
                            <Badge tone="neutral">
                              {fact.fact_type === "revenue" ? "Revenue" : "Cost"}
                            </Badge>
                            <span style={{ color: "var(--m-text-muted)" }}>
                              {fact.fact_kind.replace(/_/g, " ")}
                            </span>
                            {fact.is_credit ? <Badge tone="neutral">Credit</Badge> : null}
                          </span>
                        </Td>
                        <Td className="text-[13px]">{fact.client_name ?? "—"}</Td>
                        <Td className="text-[13px]">{fact.contract_name ?? "—"}</Td>
                        <Td className="text-[13px]">{fact.service_type ?? "—"}</Td>
                        <Td className="text-right text-[13px] tabular-nums">
                          {formatMinorAmount(fact.original_amount_minor, fact.currency)}
                        </Td>
                        <Td className="text-right text-[13px] tabular-nums">
                          {formatMinorAmount(fact.base_amount_minor, baseCurrency)}
                        </Td>
                        <Td>
                          <Badge tone={healthy ? "success" : "warning"}>{statusText}</Badge>
                        </Td>
                        <Td className="text-[13px]">
                          {fact.description !== null && fact.description.trim() !== ""
                            ? fact.description
                            : fact.document_number !== null
                              ? `Document ${fact.document_number}`
                              : "—"}
                        </Td>
                      </Tr>
                    );
                  })}
                </tbody>
              </Table>
            </TableFrame>
          )}
        </>
      ) : null}
    </Card>
  );
}
