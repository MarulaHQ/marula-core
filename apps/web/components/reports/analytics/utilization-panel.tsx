"use client";

// issue 419 utilization trends — filters, summary, per-period bar view, table and
// the time-entry drill-down behind the same filters.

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
import { LocalTime } from "../../local-time";
import {
  DEFAULT_UTILIZATION_FILTERS,
  analyticsErrorMessage,
  availabilityWarningLabel,
  dateRangeProblem,
  fetchUtilization,
  fetchUtilizationEntries,
  formatBucketLabel,
  formatMinutes,
  formatPercent,
  utilizationPeriodTotals,
  type AnalyticsClientOption,
  type AnalyticsServiceTypeOption,
  type AnalyticsTeamOption,
  type AnalyticsUserOption,
  type UtilizationEntriesReport,
  type UtilizationFilters,
  type UtilizationReport,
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

const BUCKET_OPTIONS = [
  { value: "day", label: "Day" },
  { value: "week", label: "Week" },
  { value: "month", label: "Month" },
] as const;

const GROUP_OPTIONS = [
  { value: "user", label: "User" },
  { value: "team", label: "Team" },
  { value: "client", label: "Client" },
] as const;

const BILLABLE_OPTIONS = [
  { value: "", label: "All time" },
  { value: "true", label: "Billable only" },
  { value: "false", label: "Non-billable only" },
] as const;

export function UtilizationPanel({
  users,
  clients,
  teams,
  serviceTypes,
  canFilterUsers,
}: {
  users: readonly AnalyticsUserOption[];
  clients: readonly AnalyticsClientOption[];
  teams: readonly AnalyticsTeamOption[];
  serviceTypes: readonly AnalyticsServiceTypeOption[];
  canFilterUsers: boolean;
}): React.JSX.Element {
  const [filters, setFilters] = useState<UtilizationFilters>(() => ({
    ...DEFAULT_UTILIZATION_FILTERS,
  }));
  const [report, setReport] = useState<UtilizationReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const [entriesOpen, setEntriesOpen] = useState(false);

  const rangeProblem = dateRangeProblem(filters.from, filters.to);

  const update = (patch: Partial<UtilizationFilters>) => {
    setFilters((current) => ({ ...current, ...patch }));
  };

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
    fetchUtilization(filters, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) {
          setError(analyticsErrorMessage(cause, "The utilization report could not be loaded."));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [filters, reload]);

  const periods = useMemo(
    () => (report === null ? [] : utilizationPeriodTotals(report.rows)),
    [report],
  );
  const maxPeriodLogged = useMemo(
    () => periods.reduce((max, period) => Math.max(max, period.loggedMinutes), 0),
    [periods],
  );

  const resetFilters = () => {
    setFilters({ ...DEFAULT_UTILIZATION_FILTERS });
  };

  return (
    <div className="grid gap-4">
      <FilterCard
        label="Utilization filters"
        onReset={resetFilters}
        note={
          canFilterUsers
            ? "Dates are inclusive local days; with no dates the API returns the trailing 30 days."
            : "Non-manager accounts always see their own utilization. Dates are inclusive local days; with no dates the API returns the trailing 30 days."
        }
      >
        <DateField
          id="util-from"
          label="From"
          value={filters.from}
          onChange={(value) => update({ from: value })}
        />
        <DateField
          id="util-to"
          label="To"
          value={filters.to}
          onChange={(value) => update({ to: value })}
        />
        <SelectField
          id="util-bucket"
          label="Bucket"
          value={filters.bucket}
          onChange={(value) => update({ bucket: value as UtilizationFilters["bucket"] })}
          options={BUCKET_OPTIONS}
        />
        <SelectField
          id="util-group"
          label="Group by"
          value={filters.group_by}
          onChange={(value) => update({ group_by: value as UtilizationFilters["group_by"] })}
          options={GROUP_OPTIONS}
        />
        {canFilterUsers ? (
          <SelectField
            id="util-user"
            label="User"
            value={filters.user_id}
            onChange={(value) => update({ user_id: value })}
            options={[
              { value: "", label: "All users" },
              ...users.map((user) => ({ value: user.id, label: user.display_name })),
            ]}
          />
        ) : null}
        <SelectField
          id="util-team"
          label="Team"
          value={filters.team_id}
          onChange={(value) => update({ team_id: value })}
          options={[
            { value: "", label: "All teams" },
            ...teams.map((team) => ({ value: team.id, label: team.name })),
          ]}
        />
        <SelectField
          id="util-client"
          label="Client"
          value={filters.client_id}
          onChange={(value) => update({ client_id: value })}
          options={[
            { value: "", label: "All clients" },
            ...clients.map((client) => ({ value: client.id, label: client.name })),
          ]}
        />
        <ServiceTypeField
          id="util-service"
          label="Service type"
          value={filters.service_type}
          onChange={(value) => update({ service_type: value })}
          serviceTypes={serviceTypes}
        />
        <SelectField
          id="util-billable"
          label="Billable"
          value={filters.billable}
          onChange={(value) => update({ billable: value as UtilizationFilters["billable"] })}
          options={BILLABLE_OPTIONS}
        />
      </FilterCard>

      {rangeProblem !== null ? <InlineAlert>{rangeProblem}</InlineAlert> : null}

      {rangeProblem === null && loading ? (
        <Card className="p-4">
          <LoadingPanel label="Loading utilization report" />
        </Card>
      ) : null}

      {rangeProblem === null && !loading && error !== null ? (
        <Card className="p-4">
          <ErrorPanel
            title="Utilization report unavailable"
            message={error}
            onRetry={() => setReload((value) => value + 1)}
          />
        </Card>
      ) : null}

      {rangeProblem === null && !loading && error === null && report !== null ? (
        <>
          <MetricsGrid>
            <MetricCard
              label="Utilization"
              value={formatPercent(report.summary.utilization_pct)}
              hint={
                report.summary.utilization_pct === null
                  ? "No expected capacity in this window"
                  : "Billable minutes / expected minutes"
              }
            />
            <MetricCard
              label="Logged"
              value={formatMinutes(report.summary.logged_minutes)}
              hint={`${report.summary.entry_count} time ${report.summary.entry_count === 1 ? "entry" : "entries"}`}
            />
            <MetricCard
              label="Billable"
              value={formatMinutes(report.summary.billable_minutes)}
              hint="Billable minutes"
            />
            <MetricCard
              label="Non-billable"
              value={formatMinutes(report.summary.non_billable_minutes)}
              hint="Non-billable minutes"
            />
            <MetricCard
              label="Expected"
              value={formatMinutes(report.summary.expected_minutes)}
              hint="Capacity minutes"
            />
          </MetricsGrid>

          <StatusNote
            title="Availability warnings"
            items={report.warnings.map(
              (warning) => `${warning.label}: ${availabilityWarningLabel(warning.status)}`,
            )}
          />

          <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
            Window {report.from} to {report.to} · {report.bucket} buckets grouped by{" "}
            {report.group_by} · coverage {report.coverage}
          </p>

          {periods.length > 0 ? (
            <Card className="grid gap-3 p-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <h2 className="text-[16px] font-semibold" style={{ color: "var(--m-text)" }}>
                  Logged vs billable by period
                </h2>
                <div
                  className="flex flex-wrap items-center gap-3 text-[12px]"
                  style={{ color: "var(--m-text-muted)" }}
                >
                  <span className="inline-flex items-center gap-1">
                    <span
                      aria-hidden="true"
                      style={{
                        display: "inline-block",
                        width: 10,
                        height: 10,
                        borderRadius: 999,
                        background: "var(--m-chart-1)",
                      }}
                    />
                    Billable
                  </span>
                  <span className="inline-flex items-center gap-1">
                    <span
                      aria-hidden="true"
                      style={{
                        display: "inline-block",
                        width: 10,
                        height: 10,
                        borderRadius: 999,
                        background: "var(--m-chart-2)",
                      }}
                    />
                    Other logged
                  </span>
                </div>
              </div>
              <figure
                aria-label={`Logged and billable minutes by ${report.bucket} bucket`}
                className="grid gap-2"
                style={{ margin: 0 }}
              >
                {periods.map((period) => {
                  const width =
                    maxPeriodLogged > 0
                      ? Math.round((period.loggedMinutes / maxPeriodLogged) * 100)
                      : 0;
                  const billableShare =
                    period.loggedMinutes > 0
                      ? (period.billableMinutes / period.loggedMinutes) * 100
                      : 0;
                  return (
                    <div
                      key={period.period}
                      className="grid items-center gap-2"
                      style={{ gridTemplateColumns: "7rem 1fr auto" }}
                      title={`${formatBucketLabel(period.period, report.bucket)}: logged ${formatMinutes(period.loggedMinutes)}, billable ${formatMinutes(period.billableMinutes)}`}
                    >
                      <span
                        className="truncate text-[12px] tabular-nums"
                        style={{ color: "var(--m-text-secondary)" }}
                      >
                        {formatBucketLabel(period.period, report.bucket)}
                      </span>
                      <div
                        className="overflow-hidden rounded-full"
                        style={{ height: 12, background: "var(--m-surface-2)" }}
                        aria-hidden="true"
                      >
                        <div
                          className="flex overflow-hidden rounded-full"
                          style={{ height: "100%", width: `${width}%` }}
                        >
                          <span
                            style={{
                              width: `${billableShare}%`,
                              background: "var(--m-chart-1)",
                            }}
                          />
                          <span style={{ flex: 1, background: "var(--m-chart-2)" }} />
                        </div>
                      </div>
                      <span
                        className="whitespace-nowrap text-[12px] tabular-nums"
                        style={{ color: "var(--m-text-secondary)" }}
                      >
                        {formatMinutes(period.loggedMinutes)}
                        <span className="sr-only">
                          {`, billable ${formatMinutes(period.billableMinutes)}`}
                        </span>
                      </span>
                    </div>
                  );
                })}
                <figcaption className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                  Bar length is logged minutes; the first segment is billable minutes. The table
                  below carries the exact figures.
                </figcaption>
              </figure>
            </Card>
          ) : null}

          {report.rows.length === 0 ? (
            <Card className="p-4">
              <EmptyPanel
                title="No utilization rows"
                hint="No capacity or logged time matches these filters in this window."
              />
            </Card>
          ) : (
            <TableFrame label="Utilization rows">
              <Table className="m-insight-table">
                <thead>
                  <tr>
                    <Th sortable={false} resizable={false}>Period</Th>
                    <Th sortable={false} resizable={false}>Group</Th>
                    <Th sortable={false} resizable={false} className="text-right">Expected</Th>
                    <Th sortable={false} resizable={false} className="text-right">Logged</Th>
                    <Th sortable={false} resizable={false} className="text-right">Billable</Th>
                    <Th sortable={false} resizable={false} className="text-right">Non-billable</Th>
                    <Th sortable={false} resizable={false} className="text-right">Utilization</Th>
                    <Th sortable={false} resizable={false} className="text-right">Entries</Th>
                  </tr>
                </thead>
                <tbody>
                  {report.rows.map((row) => (
                    <Tr key={`${row.period}-${row.group_id ?? "none"}-${row.label}`}>
                      <Td className="whitespace-nowrap text-[13px] tabular-nums">
                        {formatBucketLabel(row.period, report.bucket)}
                      </Td>
                      <Td className="text-[13px] font-medium">{row.label}</Td>
                      <Td className="text-right text-[13px] tabular-nums">
                        {formatMinutes(row.expected_minutes)}
                      </Td>
                      <Td className="text-right text-[13px] tabular-nums">
                        {formatMinutes(row.logged_minutes)}
                      </Td>
                      <Td className="text-right text-[13px] tabular-nums">
                        {formatMinutes(row.billable_minutes)}
                      </Td>
                      <Td className="text-right text-[13px] tabular-nums">
                        {formatMinutes(row.non_billable_minutes)}
                      </Td>
                      <Td className="text-right text-[13px] tabular-nums">
                        {formatPercent(row.utilization_pct)}
                      </Td>
                      <Td className="text-right text-[13px] tabular-nums">{row.entry_count}</Td>
                    </Tr>
                  ))}
                </tbody>
              </Table>
            </TableFrame>
          )}

          <Card className="grid gap-3 p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="grid gap-1">
                <h2 className="text-[16px] font-semibold" style={{ color: "var(--m-text)" }}>
                  Underlying time entries
                </h2>
                <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                  The logged time behind the current filters, newest first.
                </p>
              </div>
              <Button
                variant="secondary"
                size="sm"
                aria-expanded={entriesOpen}
                aria-controls="utilization-entries"
                onClick={() => setEntriesOpen((open) => !open)}
              >
                {entriesOpen ? "Hide entries" : "Show entries"}
              </Button>
            </div>
            <div id="utilization-entries">
              {entriesOpen ? (
                <UtilizationEntries
                  filters={filters}
                  teamFilterActive={filters.team_id !== ""}
                />
              ) : null}
            </div>
          </Card>
        </>
      ) : null}
    </div>
  );
}

function UtilizationEntries({
  filters,
  teamFilterActive,
}: {
  filters: UtilizationFilters;
  teamFilterActive: boolean;
}): React.JSX.Element {
  const [report, setReport] = useState<UtilizationEntriesReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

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
    fetchUtilizationEntries(filters, 200, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setReport(data);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) {
          setError(analyticsErrorMessage(cause, "Time entries could not be loaded."));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [filters, reload]);

  if (loading) return <LoadingPanel label="Loading time entries" />;
  if (error !== null) {
    return (
      <ErrorPanel
        title="Time entries could not be loaded"
        message={error}
        onRetry={() => setReload((value) => value + 1)}
      />
    );
  }
  if (report === null) return <></>;

  return (
    <div className="grid gap-2">
      {teamFilterActive ? (
        <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
          Team is not a filter on the entry list; entries match the user, client, service type and
          billable filters.
        </p>
      ) : null}
      {report.truncated ? (
        <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
          Showing the first {report.rows.length} entries. Narrow the filters to see more.
        </p>
      ) : null}
      {report.rows.length === 0 ? (
        <EmptyPanel
          title="No time entries"
          hint="No entries match these filters in this window."
        />
      ) : (
        <TableFrame label="Utilization time entries">
          <Table className="m-insight-table">
            <thead>
              <tr>
                <Th sortable={false} resizable={false}>Started</Th>
                <Th sortable={false} resizable={false}>User</Th>
                <Th sortable={false} resizable={false}>Client</Th>
                <Th sortable={false} resizable={false}>Ticket</Th>
                <Th sortable={false} resizable={false}>Work type</Th>
                <Th sortable={false} resizable={false} className="text-right">Minutes</Th>
                <Th sortable={false} resizable={false}>Billable</Th>
              </tr>
            </thead>
            <tbody>
              {report.rows.map((row) => (
                <Tr key={row.id}>
                  <Td className="whitespace-nowrap text-[13px] tabular-nums">
                    <LocalTime value={row.started_at} kind="datetime" />
                  </Td>
                  <Td className="text-[13px]">{row.user_display_name}</Td>
                  <Td className="text-[13px]">{row.client_name ?? "—"}</Td>
                  <Td className="text-[13px] tabular-nums">{row.ticket_number ?? "—"}</Td>
                  <Td className="text-[13px]">
                    {row.work_type !== null && row.work_type.trim() !== ""
                      ? row.work_type
                      : "Uncategorized"}
                  </Td>
                  <Td className="text-right text-[13px] tabular-nums">
                    {formatMinutes(row.minutes)}
                  </Td>
                  <Td>
                    <Badge tone={row.billable ? "success" : "neutral"}>
                      {row.billable ? "Billable" : "Non-billable"}
                    </Badge>
                  </Td>
                </Tr>
              ))}
            </tbody>
          </Table>
        </TableFrame>
      )}
    </div>
  );
}
