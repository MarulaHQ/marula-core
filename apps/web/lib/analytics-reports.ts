// Analytics reports data access (issue 419-issue 422).
//
// Purpose: typed reads for the four business-analytics surfaces — utilization
// trends, MRR variance, profitability and churn cohorts — plus their drill-down
// endpoints. The shapes below mirror the DTOs in
// `crates/core-api/src/routes/analytics_reports.rs`.
//
// Transport note: these reads use the authenticated fetch helper against
// `apiBaseUrl()` (the same pattern the quarantine admin surface uses).
//
// Non-purpose: no React, no rendering, no HTML escaping.

import { formatNumber } from "@marula-core/ui";
import { apiBaseUrl, authHeaders, refreshAccessTokens } from "./api";
import { friendlyMutationText } from "./error-copy";
import { fmtMins } from "./format";

export type UtilizationBucket = "day" | "week" | "month";
export type UtilizationGroupBy = "user" | "team" | "client";
export type ProfitabilityGroupBy = "client" | "contract" | "service_type";
export type ProfitabilitySort =
  | "label"
  | "revenue_base_minor"
  | "cost_base_minor"
  | "margin_base_minor"
  | "costed_minutes"
  | "uncosted_minutes";
export type SortDirection = "asc" | "desc";
export type CohortGrain = "month" | "quarter";

// --- option shapes shared with the report controls --------------------------

export interface AnalyticsUserOption {
  id: string;
  display_name: string;
  email: string;
}

export interface AnalyticsClientOption {
  id: string;
  name: string;
}

export interface AnalyticsTeamOption {
  id: string;
  name: string;
}

export interface AnalyticsContractOption {
  id: string;
  name: string;
  number: string;
  client_id: string;
}

export interface AnalyticsServiceTypeOption {
  slug: string;
  label: string;
}

// --- issue 419 utilization -------------------------------------------------------

export interface UtilizationQuery {
  from?: string;
  to?: string;
  bucket?: UtilizationBucket;
  group_by?: UtilizationGroupBy;
  user_id?: string;
  team_id?: string;
  client_id?: string;
  service_type?: string;
  billable?: boolean;
}

export interface UtilizationFilters {
  from: string;
  to: string;
  bucket: UtilizationBucket;
  group_by: UtilizationGroupBy;
  user_id: string;
  team_id: string;
  client_id: string;
  service_type: string;
  /** "" = both, "true" = billable only, "false" = non-billable only. */
  billable: "" | "true" | "false";
}

export const DEFAULT_UTILIZATION_FILTERS: UtilizationFilters = {
  from: "",
  to: "",
  bucket: "day",
  group_by: "user",
  user_id: "",
  team_id: "",
  client_id: "",
  service_type: "",
  billable: "",
};

export interface UtilizationRow {
  period: string;
  group_id: string | null;
  label: string;
  expected_minutes: number | null;
  logged_minutes: number;
  billable_minutes: number;
  non_billable_minutes: number;
  utilization_pct: number | null;
  entry_count: number;
}

export interface UtilizationSummary {
  expected_minutes: number;
  logged_minutes: number;
  billable_minutes: number;
  non_billable_minutes: number;
  utilization_pct: number | null;
  entry_count: number;
}

export interface AvailabilityWarning {
  user_id: string;
  label: string;
  status: string;
}

export interface UtilizationReport {
  kind: string;
  view: string;
  from: string;
  to: string;
  bucket: UtilizationBucket;
  group_by: UtilizationGroupBy;
  rows: UtilizationRow[];
  summary: UtilizationSummary;
  warnings: AvailabilityWarning[];
  coverage: string;
}

export interface UtilizationEntriesQuery {
  from?: string;
  to?: string;
  user_id?: string;
  client_id?: string;
  service_type?: string;
  billable?: boolean;
  limit?: number;
}

export interface UtilizationEntryRow {
  id: string;
  started_at: string;
  day_utc: string;
  user_id: string;
  user_display_name: string;
  client_id: string | null;
  client_name: string | null;
  ticket_id: string | null;
  ticket_number: string | null;
  minutes: number;
  billable: boolean;
  work_type: string | null;
}

export interface UtilizationEntriesReport {
  kind: string;
  from: string;
  to: string;
  rows: UtilizationEntryRow[];
  truncated: boolean;
}

export interface UtilizationPeriodTotal {
  period: string;
  loggedMinutes: number;
  billableMinutes: number;
  nonBillableMinutes: number;
}

export function utilizationQueryParams(filters: UtilizationFilters): UtilizationQuery {
  return {
    ...(filters.from !== "" ? { from: filters.from } : {}),
    ...(filters.to !== "" ? { to: filters.to } : {}),
    bucket: filters.bucket,
    group_by: filters.group_by,
    ...(filters.user_id !== "" ? { user_id: filters.user_id } : {}),
    ...(filters.team_id !== "" ? { team_id: filters.team_id } : {}),
    ...(filters.client_id !== "" ? { client_id: filters.client_id } : {}),
    ...(filters.service_type !== "" ? { service_type: filters.service_type } : {}),
    ...(filters.billable !== "" ? { billable: filters.billable === "true" } : {}),
  };
}

export function utilizationEntriesQueryParams(
  filters: UtilizationFilters,
  limit = 200,
): UtilizationEntriesQuery {
  return {
    ...(filters.from !== "" ? { from: filters.from } : {}),
    ...(filters.to !== "" ? { to: filters.to } : {}),
    ...(filters.user_id !== "" ? { user_id: filters.user_id } : {}),
    ...(filters.client_id !== "" ? { client_id: filters.client_id } : {}),
    ...(filters.service_type !== "" ? { service_type: filters.service_type } : {}),
    ...(filters.billable !== "" ? { billable: filters.billable === "true" } : {}),
    limit,
  };
}

/** Sums the per-period bars across whatever grouping the table currently uses. */
export function utilizationPeriodTotals(rows: readonly UtilizationRow[]): UtilizationPeriodTotal[] {
  const byPeriod = new Map<string, UtilizationPeriodTotal>();
  for (const row of rows) {
    const current = byPeriod.get(row.period);
    if (current === undefined) {
      byPeriod.set(row.period, {
        period: row.period,
        loggedMinutes: row.logged_minutes,
        billableMinutes: row.billable_minutes,
        nonBillableMinutes: row.non_billable_minutes,
      });
    } else {
      current.loggedMinutes += row.logged_minutes;
      current.billableMinutes += row.billable_minutes;
      current.nonBillableMinutes += row.non_billable_minutes;
    }
  }
  return [...byPeriod.values()].sort((a, b) => a.period.localeCompare(b.period));
}

// --- issue 420 MRR variance ------------------------------------------------------

export interface MrrVarianceQuery {
  from?: string;
  to?: string;
  client_id?: string;
  contract_type?: string;
  currency?: string;
}

export interface MrrVarianceFilters {
  from: string;
  to: string;
  client_id: string;
  currency: string;
  contract_type: string;
}

export const DEFAULT_MRR_FILTERS: MrrVarianceFilters = {
  from: "",
  to: "",
  client_id: "",
  currency: "",
  contract_type: "",
};

export interface MrrMovementBreakdown {
  movement: string;
  base_minor: number;
  unconverted_count: number;
  count: number;
}

export interface MrrVarianceMonth {
  month: string;
  expected_base_minor: number;
  expected_unconverted_count: number;
  expected_complete: boolean;
  actual_base_minor: number;
  actual_unconverted_count: number;
  actual_complete: boolean;
  collected_base_minor: number;
  collected_unconverted_count: number;
  variance_base_minor: number | null;
  pre_coverage: boolean;
  movements: MrrMovementBreakdown[];
}

export interface MrrVarianceSummary {
  expected_base_minor: number;
  actual_base_minor: number;
  collected_base_minor: number;
  variance_base_minor: number | null;
  expected_unconverted_count: number;
  actual_unconverted_count: number;
  collected_unconverted_count: number;
}

export interface MrrVarianceReport {
  kind: string;
  view: string;
  from: string;
  to: string;
  coverage_starts_on: string | null;
  rows: MrrVarianceMonth[];
  summary: MrrVarianceSummary;
  warnings: string[];
}

export function mrrVarianceQueryParams(filters: MrrVarianceFilters): MrrVarianceQuery {
  const currency = filters.currency.trim();
  const contractType = filters.contract_type.trim();
  return {
    ...(filters.from !== "" ? { from: filters.from } : {}),
    ...(filters.to !== "" ? { to: filters.to } : {}),
    ...(filters.client_id !== "" ? { client_id: filters.client_id } : {}),
    ...(currency !== "" ? { currency } : {}),
    ...(contractType !== "" ? { contract_type: contractType } : {}),
  };
}

// --- issue 421 profitability -----------------------------------------------------

export interface ProfitabilityQuery {
  from?: string;
  to?: string;
  group_by?: ProfitabilityGroupBy;
  client_id?: string;
  contract_id?: string;
  service_type?: string;
  sort?: ProfitabilitySort;
  direction?: SortDirection;
  limit?: number;
}

export interface ProfitabilityFilters {
  from: string;
  to: string;
  group_by: ProfitabilityGroupBy;
  sort: ProfitabilitySort;
  direction: SortDirection;
  client_id: string;
  contract_id: string;
  service_type: string;
}

export const DEFAULT_PROFITABILITY_FILTERS: ProfitabilityFilters = {
  from: "",
  to: "",
  group_by: "client",
  sort: "label",
  direction: "asc",
  client_id: "",
  contract_id: "",
  service_type: "",
};

export interface ProfitabilityRow {
  group_key: string;
  group_id: string | null;
  label: string;
  revenue_base_minor: number;
  cost_base_minor: number;
  margin_base_minor: number | null;
  margin_pct: number | null;
  unconverted_revenue_count: number;
  unknown_cost_count: number;
  costed_minutes: number;
  uncosted_minutes: number;
}

export interface ProfitabilitySummary {
  revenue_base_minor: number;
  cost_base_minor: number;
  margin_base_minor: number | null;
  margin_pct: number | null;
  unconverted_revenue_count: number;
  unknown_cost_count: number;
  costed_minutes: number;
  uncosted_minutes: number;
  groups: number;
}

export interface ProfitabilityReport {
  kind: string;
  view: string;
  from: string;
  to: string;
  group_by: ProfitabilityGroupBy;
  rows: ProfitabilityRow[];
  summary: ProfitabilitySummary;
  warnings: string[];
}

export interface ProfitabilityFactsQuery {
  from?: string;
  to?: string;
  client_id?: string;
  contract_id?: string;
  service_type?: string;
  kind?: "revenue" | "cost";
  limit?: number;
}

export interface ProfitabilityFactRow {
  fact_type: string;
  fact_kind: string;
  fact_id: string;
  document_id: string | null;
  document_number: string | null;
  client_id: string | null;
  client_name: string | null;
  contract_id: string | null;
  contract_name: string | null;
  service_type: string | null;
  occurred_on: string;
  currency: string;
  original_amount_minor: number | null;
  base_amount_minor: number | null;
  fx_status: string;
  cost_status: string | null;
  is_credit: boolean;
  description: string | null;
}

export interface ProfitabilityFactsReport {
  kind: string;
  from: string;
  to: string;
  rows: ProfitabilityFactRow[];
  truncated: boolean;
}

export function profitabilityQueryParams(filters: ProfitabilityFilters): ProfitabilityQuery {
  const serviceType = filters.service_type.trim();
  return {
    ...(filters.from !== "" ? { from: filters.from } : {}),
    ...(filters.to !== "" ? { to: filters.to } : {}),
    group_by: filters.group_by,
    sort: filters.sort,
    direction: filters.direction,
    ...(filters.client_id !== "" ? { client_id: filters.client_id } : {}),
    ...(filters.contract_id !== "" ? { contract_id: filters.contract_id } : {}),
    ...(serviceType !== "" ? { service_type: serviceType } : {}),
  };
}

/**
 * Builds the fact drill-down query for the current filters, narrowed to one
 * reported group when `scope` is present. A group_by row's own dimension
 * overrides the matching panel filter because that row already IS the scope
 * the user clicked.
 */
export function profitabilityFactScopeQuery(
  filters: ProfitabilityFilters,
  scope: { groupBy: ProfitabilityGroupBy; row: ProfitabilityRow } | null,
  kind: "" | "revenue" | "cost" = "",
  limit = 200,
): ProfitabilityFactsQuery {
  const serviceType = filters.service_type.trim();
  const query: ProfitabilityFactsQuery = {
    ...(filters.from !== "" ? { from: filters.from } : {}),
    ...(filters.to !== "" ? { to: filters.to } : {}),
    ...(filters.client_id !== "" ? { client_id: filters.client_id } : {}),
    ...(filters.contract_id !== "" ? { contract_id: filters.contract_id } : {}),
    ...(serviceType !== "" ? { service_type: serviceType } : {}),
  };
  if (scope !== null) {
    if (scope.groupBy === "client" && scope.row.group_id !== null) {
      query.client_id = scope.row.group_id;
    } else if (scope.groupBy === "contract" && scope.row.group_id !== null) {
      query.contract_id = scope.row.group_id;
    } else if (scope.groupBy === "service_type" && scope.row.group_key !== "") {
      query.service_type = scope.row.group_key;
    }
  }
  if (kind !== "") query.kind = kind;
  query.limit = limit;
  return query;
}

// --- issue 422 churn cohorts -----------------------------------------------------

export interface ChurnCohortQuery {
  from?: string;
  to?: string;
  cohort_from?: string;
  cohort_to?: string;
  cohort_grain?: CohortGrain;
  max_periods?: number;
}

export interface ChurnCohortFilters {
  from: string;
  to: string;
  cohort_grain: CohortGrain;
  max_periods: string;
}

export const DEFAULT_CHURN_FILTERS: ChurnCohortFilters = {
  from: "",
  to: "",
  cohort_grain: "month",
  max_periods: "12",
};

export interface CohortCell {
  period_index: number;
  period: string;
  retained_clients: number;
  churned_clients: number;
  retention_pct: number | null;
  revenue_retained_base_minor: number;
  revenue_churned_base_minor: number;
  unconverted_revenue_count: number;
}

export interface CohortRow {
  cohort: string;
  cohort_size: number;
  cells: CohortCell[];
}

export interface CohortPeriodSummary {
  period: string;
  new_clients: number;
  churned_clients: number;
  active_clients: number;
  revenue_base_minor: number;
  unconverted_revenue_count: number;
}

export interface CohortSummary {
  clients: number;
  new_clients: number;
  churned_clients: number;
  active_clients: number;
  revenue_base_minor: number;
  unconverted_revenue_count: number;
}

export interface ChurnCohortReport {
  kind: string;
  view: string;
  from: string;
  to: string;
  cohort_grain: CohortGrain;
  revenue_coverage_starts_on: string | null;
  cohorts: CohortRow[];
  periods: CohortPeriodSummary[];
  summary: CohortSummary;
  warnings: string[];
}

export function churnCohortQueryParams(filters: ChurnCohortFilters): ChurnCohortQuery {
  const parsed = Number.parseInt(filters.max_periods.trim(), 10);
  return {
    ...(filters.from !== "" ? { from: filters.from } : {}),
    ...(filters.to !== "" ? { to: filters.to } : {}),
    cohort_grain: filters.cohort_grain,
    ...(Number.isFinite(parsed) ? { max_periods: parsed } : {}),
  };
}

// --- transport --------------------------------------------------------------

type QueryValue = string | number | boolean | undefined | null;

/** Serializes query params, keeping `false` and dropping blank/undefined values. */
export function toQueryString(query: Record<string, QueryValue>): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null) continue;
    if (typeof value === "string" && value.trim() === "") continue;
    params.set(key, String(value));
  }
  const serialized = params.toString();
  return serialized === "" ? "" : `?${serialized}`;
}

const ANALYTICS_PATH = "/api/v1/analytics";

export class AnalyticsRequestError extends Error {
  readonly status: number;

  constructor(message: string, status: number) {
    super(message);
    this.name = "AnalyticsRequestError";
    this.status = status;
  }
}

/** Turns a transport or API failure into copy the panel can render. */
export function analyticsErrorMessage(
  error: unknown,
  fallback = "The analytics report could not be loaded.",
): string {
  if (error instanceof AnalyticsRequestError) return error.message;
  return friendlyMutationText(error, fallback);
}

async function analyticsFetch(url: string, signal?: AbortSignal): Promise<Response> {
  const send = () =>
    fetch(url, {
      headers: { accept: "application/json", ...authHeaders() },
      cache: "no-store",
      ...(signal === undefined ? {} : { signal }),
    });
  let response = await send();
  if (response.status !== 401) return response;
  try {
    await refreshAccessTokens();
  } catch {
    return response;
  }
  response = await send();
  return response;
}

async function analyticsGet<T>(
  path: string,
  query: Record<string, QueryValue>,
  signal?: AbortSignal,
): Promise<T> {
  const url = `${apiBaseUrl()}${ANALYTICS_PATH}${path}${toQueryString(query)}`;
  const response = await analyticsFetch(url, signal);
  if (!response.ok) {
    let body: unknown = null;
    try {
      body = await response.json();
    } catch {
      // A non-JSON error body falls back to the status line below.
    }
    const message = friendlyMutationText(
      body,
      `The analytics request failed (${response.status}).`,
    );
    throw new AnalyticsRequestError(message, response.status);
  }
  try {
    return (await response.json()) as T;
  } catch {
    throw new AnalyticsRequestError(
      "The analytics report returned an unreadable response.",
      response.status,
    );
  }
}

export async function fetchUtilization(
  filters: UtilizationFilters,
  signal?: AbortSignal,
): Promise<UtilizationReport> {
  return analyticsGet<UtilizationReport>("/utilization", {
    ...utilizationQueryParams(filters),
  }, signal);
}

export async function fetchUtilizationEntries(
  filters: UtilizationFilters,
  limit = 200,
  signal?: AbortSignal,
): Promise<UtilizationEntriesReport> {
  return analyticsGet<UtilizationEntriesReport>(
    "/utilization/entries",
    { ...utilizationEntriesQueryParams(filters, limit) },
    signal,
  );
}

export async function fetchMrrVariance(
  filters: MrrVarianceFilters,
  signal?: AbortSignal,
): Promise<MrrVarianceReport> {
  return analyticsGet<MrrVarianceReport>("/mrr-variance", {
    ...mrrVarianceQueryParams(filters),
  }, signal);
}

export async function fetchProfitability(
  filters: ProfitabilityFilters,
  signal?: AbortSignal,
): Promise<ProfitabilityReport> {
  return analyticsGet<ProfitabilityReport>("/profitability", {
    ...profitabilityQueryParams(filters),
  }, signal);
}

export async function fetchProfitabilityFacts(
  query: ProfitabilityFactsQuery,
  signal?: AbortSignal,
): Promise<ProfitabilityFactsReport> {
  return analyticsGet<ProfitabilityFactsReport>(
    "/profitability/facts",
    { ...query },
    signal,
  );
}

export async function fetchChurnCohorts(
  filters: ChurnCohortFilters,
  signal?: AbortSignal,
): Promise<ChurnCohortReport> {
  return analyticsGet<ChurnCohortReport>("/churn-cohorts", {
    ...churnCohortQueryParams(filters),
  }, signal);
}

// --- validation and formatting helpers ---------------------------------------

/** Client-side mirror of the server's non-empty range check; returns copy or null. */
export function dateRangeProblem(from: string, to: string): string | null {
  if (from !== "" && to !== "" && to < from) {
    return "The end date must be on or after the start date.";
  }
  return null;
}

/** Month-bucketed reports normalize both bounds to the first of the month. */
export function monthRangeProblem(from: string, to: string): string | null {
  if (from.length < 7 || to.length < 7) return null;
  if (to.slice(0, 7) < from.slice(0, 7)) {
    return "The end month must be on or after the start month.";
  }
  return null;
}

/** Validates the max-period input (1..24) before a request is sent. */
export function maxPeriodsProblem(raw: string): string | null {
  const trimmed = raw.trim();
  if (trimmed === "") return "Enter a maximum period count between 1 and 24.";
  if (!/^\d+$/.test(trimmed)) return "Maximum periods must be a whole number between 1 and 24.";
  const value = Number(trimmed);
  if (!Number.isInteger(value) || value < 1 || value > 24) {
    return "Maximum periods must be between 1 and 24.";
  }
  return null;
}

function isCurrencyCode(currency: string | null): currency is string {
  return currency !== null && /^[A-Za-z]{3}$/.test(currency);
}

const ZERO_DECIMAL_CURRENCIES = new Set([
  "JPY",
  "KRW",
  "VND",
  "CLP",
  "ISK",
  "XOF",
  "XAF",
  "XPF",
]);
const THREE_DECIMAL_CURRENCIES = new Set([
  "KWD",
  "BHD",
  "OMR",
  "JOD",
  "TND",
  "LYD",
  "IQD",
]);

/** ISO 4217 minor-unit exponent, mirroring `core_domain::money::CurrencyCode`. */
export function currencyExponent(currency: string | null): number {
  if (currency === null) return 2;
  const code = currency.toUpperCase();
  if (ZERO_DECIMAL_CURRENCIES.has(code)) return 0;
  if (THREE_DECIMAL_CURRENCIES.has(code)) return 3;
  return 2;
}

/** Formats a stored minor-unit amount in the org base currency (or a plain base value). */
export function formatMinorAmount(
  minor: number | null | undefined,
  currency: string | null,
  signed = false,
): string {
  if (minor === null || minor === undefined || !Number.isFinite(minor)) return "—";
  if (isCurrencyCode(currency)) {
    try {
      const exponent = currencyExponent(currency);
      return new Intl.NumberFormat(undefined, {
        style: "currency",
        currency: currency.toUpperCase(),
        ...(signed ? { signDisplay: "exceptZero" as const } : {}),
      }).format(minor / 10 ** exponent);
    } catch {
      // Invalid currency code: fall through to the plain base formatter.
    }
  }
  const value = minor / 100;
  const formatted = formatNumber(value, {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  const prefix = signed && value > 0 ? "+" : "";
  return `${prefix}${formatted} base`;
}

/** Formats a base-currency amount with an explicit sign (variance/movement). */
export function formatSignedMinorAmount(
  minor: number | null | undefined,
  currency: string | null,
): string {
  return formatMinorAmount(minor, currency, true);
}

export function formatMinutes(minutes: number | null | undefined): string {
  if (minutes === null || minutes === undefined || !Number.isFinite(minutes)) return "—";
  return fmtMins(Math.max(0, minutes));
}

/** The API returns percentages already scaled (e.g. 83.33), not ratios. */
export function formatPercent(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  const rounded = Math.round(value * 100) / 100;
  return `${new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 }).format(rounded)}%`;
}

const MONTH_NAMES = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

/** "2026-03-01" -> "Mar 2026" (string-only, no timezone shifting). */
export function formatMonthLabel(date: string): string {
  const match = /^(\d{4})-(\d{2})/.exec(date);
  if (match === null) return date;
  const year = match[1];
  const monthIndex = Number(match[2]) - 1;
  const name = MONTH_NAMES[monthIndex];
  return name === undefined ? date : `${name} ${year}`;
}

/** "2026-04-01" -> "Q2 2026". */
export function formatQuarterLabel(date: string): string {
  const match = /^(\d{4})-(\d{2})/.exec(date);
  if (match === null) return date;
  const quarter = Math.floor((Number(match[2]) - 1) / 3) + 1;
  return `Q${quarter} ${match[1]}`;
}

export function formatBucketLabel(period: string, bucket: UtilizationBucket): string {
  if (bucket === "month") return formatMonthLabel(period);
  if (bucket === "week") return `Week of ${period}`;
  return period;
}

export function formatCohortLabel(period: string, grain: CohortGrain): string {
  return grain === "quarter" ? formatQuarterLabel(period) : formatMonthLabel(period);
}

export function cohortPeriodColumnLabel(grain: CohortGrain, index: number): string {
  return `${grain === "quarter" ? "Q" : "M"}${index}`;
}

const AVAILABILITY_WARNING_COPY: Readonly<Record<string, string>> = {
  no_calendar: "No calendar connected — capacity is excluded from expected minutes.",
  timezone_missing: "Time zone missing — capacity is excluded from expected minutes.",
};

export function availabilityWarningLabel(status: string): string {
  return AVAILABILITY_WARNING_COPY[status] ?? status.replace(/_/g, " ");
}

const MOVEMENT_LABELS: Readonly<Record<string, string>> = {
  new: "New",
  expansion: "Expansion",
  contraction: "Contraction",
  paused: "Paused",
  resumed: "Resumed",
  churned: "Churned",
  other: "Other",
};

export function movementLabel(movement: string): string {
  return MOVEMENT_LABELS[movement] ?? movement.replace(/_/g, " ");
}

const PROFIT_GROUP_LABELS: Readonly<Record<ProfitabilityGroupBy, string>> = {
  client: "client",
  contract: "contract",
  service_type: "service type",
};

export function profitGroupLabel(groupBy: ProfitabilityGroupBy): string {
  return PROFIT_GROUP_LABELS[groupBy];
}
