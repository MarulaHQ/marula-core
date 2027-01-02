// Payroll export wire types and manual fetch helpers for /settings/payroll.
//
// Purpose: mirror the backend payroll DTOs without waiting on regenerated
// SDK types for the new surface, and keep the auth/refresh/error handling in
// one place. The backend is authoritative for authorization, sealing and
// validation; this module never holds a credential value past the submit
// call that sends it.
//
// Boundary: Marula exports APPROVED TIME only. This UI says so plainly and
// never presents payroll as a calculation, tax filing or direct deposit.

import { apiBaseUrl, authHeaders, refreshAccessTokens } from "./api";

export type PayrollHandoffMode = "file_artifact" | "api_submission";

export interface PayrollPayTypeView {
  code: string;
  label: string;
  column: string;
}

export interface PayrollSettingFieldView {
  key: string;
  label: string;
  hint: string;
  required: boolean;
  default: string | null;
  format: "text" | "alphanumeric" | "digits" | string;
  min_len: number;
  max_len: number;
  uppercase: boolean;
}

export interface PayrollProviderView {
  key: string;
  display_name: string;
  description: string;
  setup_guidance: string;
  worker_identifier_label: string;
  worker_identifier_hint: string;
  pay_code_hint: string;
  handoff_mode: PayrollHandoffMode;
  supports_connection_test: boolean;
  supports_mapping_validation: boolean;
  supports_status_reconciliation: boolean;
  supports_worker_refresh: boolean;
  secret_fields: string[];
  settings_fields: PayrollSettingFieldView[];
  pay_types: PayrollPayTypeView[];
  worker_identifier_format: "text" | "digits" | "alphanumeric" | string;
  bundled: boolean;
}

export interface PayrollConnectionView {
  id: string;
  provider_key: string;
  provider_name: string;
  label: string;
  base_url: string | null;
  settings: Record<string, unknown>;
  secrets_set: string[];
  secrets_unreadable: boolean;
  mapping_version: number;
  worker_mapping_count: number;
  pay_code_mapping_count: number;
  run_count: number;
  status: "unconfigured" | "connected" | "error";
  status_detail: string | null;
  last_tested_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface WorkerView {
  user_id: string;
  display_name: string;
  email: string;
  provider_worker_id: string;
  provider_display_name: string | null;
  provider_status: string | null;
  updated_at: string;
}

export interface PayCodeMappingView {
  source_key: string;
  provider_pay_code: string;
  provider_label: string | null;
  updated_at: string;
}

export interface PayCodeOptionView {
  key: string;
  label: string;
  standard: boolean;
}

export interface MappingHealthView {
  mapping_version: number;
  unmapped_workers: { user_id: string; display_name: string; email: string }[];
  unmapped_pay_codes: PayCodeOptionView[];
  pay_code_options: PayCodeOptionView[];
  provider_key: string;
  provider_name: string;
  worker_identifier_label: string;
  worker_identifier_hint: string;
  pay_code_hint: string;
  worker_identifier_format: string;
  pay_types: PayrollPayTypeView[];
  settings_fields: PayrollSettingFieldView[];
}

export interface ExcludedStatusView {
  entries: number;
  minutes: number;
}

export interface ExcludedCountsView {
  draft: ExcludedStatusView;
  submitted: ExcludedStatusView;
  rejected: ExcludedStatusView;
}

export interface PreviewEntryView {
  entry_id: string;
  user_id: string;
  display_name: string;
  email: string;
  work_date: string;
  started_at: string;
  minutes: number;
  billable: boolean;
  work_type: string | null;
  category_label: string | null;
  pay_code_key: string;
  notes: string | null;
  reference: string | null;
}

export interface WorkerTotalView {
  user_id: string;
  display_name: string;
  minutes: number;
  entries: number;
}

export interface PayCodeTotalView {
  pay_code_key: string;
  minutes: number;
  entries: number;
}

export interface UnmappedWorkerView {
  user_id: string;
  display_name: string;
  email: string;
  entry_ids: string[];
  minutes: number;
}

export interface UnmappedPayCodeView {
  source_key: string;
  entry_ids: string[];
  minutes: number;
}

export interface MappingRefusalView {
  unmapped_workers: UnmappedWorkerView[];
  unmapped_pay_codes: UnmappedPayCodeView[];
}

export interface DatasetView {
  schema_version: number;
  period_from: string;
  period_to: string;
  timezone: string;
  period_start_utc: string;
  period_end_utc: string;
  entries: PreviewEntryView[];
  excluded_counts: ExcludedCountsView;
  worker_totals: WorkerTotalView[];
  pay_code_totals: PayCodeTotalView[];
  total_minutes: number;
  total_entries: number;
}

export interface PreviewResponse {
  connection_id: string;
  provider_key: string;
  mapping_version: number;
  dataset: DatasetView;
  unmapped: MappingRefusalView;
}

export interface DatasetDiffView {
  added_entries: number;
  removed_entries: number;
  changed_entries: number;
  minutes_delta: number;
  before_total_minutes: number;
  after_total_minutes: number;
  changes: {
    entry_id: string;
    kind: string;
    before_minutes: number | null;
    after_minutes: number | null;
  }[];
}

export interface RunSummaryView {
  id: string;
  connection_id: string;
  connection_label: string;
  provider_key: string;
  period_from: string;
  period_to: string;
  timezone: string;
  status: "draft" | "ready" | "submitted" | "succeeded" | "held" | "failed";
  run_version: number;
  total_minutes: number;
  total_entries: number;
  total_workers: number;
  content_hash: string | null;
  provider_reference: string | null;
  error_code: string | null;
  error_detail: string | null;
  retry_of_run_id: string | null;
  previous_run_id: string | null;
  created_at: string;
  updated_at: string;
  submitted_at: string | null;
}

export interface RunDetailView extends RunSummaryView {
  artifact_filename: string | null;
  has_artifact: boolean;
  mapping_version: number;
  dataset: DatasetView;
  mappings: {
    mapping_version: number;
    workers: WorkerView[];
    pay_codes: PayCodeMappingView[];
  };
  refusal: MappingRefusalView | null;
  diff: DatasetDiffView | null;
}

export interface RunMutationResponse extends RunDetailView {
  mutation: { seq: number; version: number; idempotency_key: string | null };
}

export interface RunListResponse {
  runs: RunSummaryView[];
  total: number;
  limit: number;
  offset: number;
}

export interface TestConnectionResponse {
  ok: boolean;
  detail: string;
  account: string | null;
  status: "connected" | "error";
  tested_at: string;
}

export type PayrollResult<T> =
  | { ok: true; data: T; status: number }
  | { ok: false; status: number; message: string; forbidden: boolean };

function errorMessage(body: unknown, fallback: string): string {
  if (typeof body === "object" && body !== null) {
    const record = body as Record<string, unknown>;
    const error = record.error;
    if (typeof error === "object" && error !== null) {
      const message = (error as Record<string, unknown>).message;
      if (typeof message === "string" && message.length > 0) return message;
    }
    if (typeof error === "string" && error.length > 0) return error;
    if (typeof record.message === "string" && record.message.length > 0) return record.message;
  }
  return fallback;
}

async function request<T>(
  path: string,
  init: RequestInit = {},
  headers: Record<string, string> = {},
): Promise<PayrollResult<T>> {
  const send = () => {
    // `init.headers` carries the JSON content-type from `jsonInit`; merging
    // it explicitly keeps mutations from losing it when the caller passes
    // no per-call header map (a body without content-type is a 415).
    const merged = new Headers(init.headers);
    for (const [name, value] of Object.entries(authHeaders())) merged.set(name, value);
    merged.set("accept", "application/json");
    for (const [name, value] of Object.entries(headers)) merged.set(name, value);
    return fetch(`${apiBaseUrl()}${path}`, { ...init, headers: merged });
  };
  try {
    let response = await send();
    if (response.status === 401) {
      try {
        await refreshAccessTokens();
        response = await send();
      } catch {
        // fall through with the 401 response
      }
    }
    // 204/205 responses have no body and complete successfully (DELETE).
    if (response.status === 204 || response.status === 205) {
      return { ok: true, data: null as T, status: response.status };
    }
    let body: unknown = null;
    try {
      body = await response.json();
    } catch {
      if (response.ok) {
        // A 2xx response whose required JSON body cannot be read may follow a
        // committed mutation; report it as ambiguous (status 0) so callers
        // retain their idempotency key instead of rotating it.
        return {
          ok: false,
          status: 0,
          forbidden: false,
          message:
            "The payroll service response was interrupted — check the connection and try again.",
        };
      }
    }
    if (!response.ok) {
      return {
        ok: false,
        status: response.status,
        forbidden: response.status === 403,
        message: errorMessage(body, `The request did not succeed (${response.status}).`),
      };
    }
    return { ok: true, data: body as T, status: response.status };
  } catch {
    return {
      ok: false,
      status: 0,
      forbidden: false,
      message: "The payroll service could not be reached — check the connection and try again.",
    };
  }
}

function jsonInit(method: string, body: unknown): RequestInit {
  return {
    method,
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  };
}

export function newPayrollKey(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export const payrollApi = {
  providers: () => request<{ providers: PayrollProviderView[] }>("/api/v1/org/payroll/providers"),
  connections: () => request<PayrollConnectionView[]>("/api/v1/org/payroll/connections"),
  createConnection: (body: {
    provider_key: string;
    label: string;
    base_url?: string;
    settings?: Record<string, unknown>;
    secrets?: Record<string, string>;
  }) => request<PayrollConnectionView>("/api/v1/org/payroll/connections", jsonInit("POST", body)),
  updateConnection: (
    id: string,
    body: {
      label?: string;
      base_url?: string;
      settings?: Record<string, unknown>;
      secrets?: Record<string, string>;
      clear_secrets?: boolean;
    },
  ) =>
    request<PayrollConnectionView>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(id)}`,
      jsonInit("PATCH", body),
    ),
  deleteConnection: (id: string) =>
    request<void>(`/api/v1/org/payroll/connections/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  testConnection: (id: string) =>
    request<TestConnectionResponse>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(id)}/test`,
      { method: "POST" },
    ),
  workerMappings: (id: string, search: string) =>
    request<{ mapping_version: number; mappings: WorkerView[] }>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(id)}/worker-mappings${
        search.trim() === "" ? "" : `?search=${encodeURIComponent(search.trim())}`
      }`,
    ),
  putWorkerMapping: (
    connectionId: string,
    userId: string,
    body: { provider_worker_id: string; provider_display_name?: string },
  ) =>
    request<{ mapping_version: number; mapping: WorkerView }>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(connectionId)}/worker-mappings/${encodeURIComponent(userId)}`,
      jsonInit("PUT", body),
    ),
  deleteWorkerMapping: (connectionId: string, userId: string) =>
    request<void>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(connectionId)}/worker-mappings/${encodeURIComponent(userId)}`,
      { method: "DELETE" },
    ),
  payCodeMappings: (id: string) =>
    request<{ mapping_version: number; mappings: PayCodeMappingView[] }>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(id)}/pay-code-mappings`,
    ),
  putPayCodeMapping: (
    connectionId: string,
    sourceKey: string,
    body: { provider_pay_code: string; provider_label?: string },
  ) =>
    request<{ mapping_version: number; mapping: PayCodeMappingView }>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(connectionId)}/pay-code-mappings/${encodeURIComponent(sourceKey)}`,
      jsonInit("PUT", body),
    ),
  deletePayCodeMapping: (connectionId: string, sourceKey: string) =>
    request<void>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(connectionId)}/pay-code-mappings/${encodeURIComponent(sourceKey)}`,
      { method: "DELETE" },
    ),
  mappingHealth: (id: string) =>
    request<MappingHealthView>(
      `/api/v1/org/payroll/connections/${encodeURIComponent(id)}/mappings/health`,
    ),
  preview: (connectionId: string, periodFrom: string, periodTo: string, timezone: string) => {
    const params = new URLSearchParams({
      connection_id: connectionId,
      period_from: periodFrom,
      period_to: periodTo,
    });
    if (timezone.trim() !== "") params.set("timezone", timezone.trim());
    return request<PreviewResponse>(`/api/v1/org/payroll/preview?${params.toString()}`);
  },
  createRun: (body: {
    connection_id: string;
    period_from: string;
    period_to: string;
    timezone?: string;
    idempotency_key: string;
  }) => request<RunMutationResponse>("/api/v1/org/payroll/runs", jsonInit("POST", body)),
  listRuns: (query: {
    connection_id?: string;
    status?: string;
    limit?: number;
    offset?: number;
  }) => {
    const params = new URLSearchParams();
    if (query.connection_id) params.set("connection_id", query.connection_id);
    if (query.status) params.set("status", query.status);
    if (query.limit !== undefined) params.set("limit", String(query.limit));
    if (query.offset !== undefined) params.set("offset", String(query.offset));
    const suffix = params.toString() === "" ? "" : `?${params.toString()}`;
    return request<RunListResponse>(`/api/v1/org/payroll/runs${suffix}`);
  },
  getRun: (id: string) =>
    request<RunDetailView>(`/api/v1/org/payroll/runs/${encodeURIComponent(id)}`),
  submitRun: (id: string, idempotencyKey: string) =>
    request<RunMutationResponse>(
      `/api/v1/org/payroll/runs/${encodeURIComponent(id)}/submit`,
      jsonInit("POST", { idempotency_key: idempotencyKey }),
    ),
  retryRun: (id: string, idempotencyKey: string) =>
    request<RunMutationResponse>(
      `/api/v1/org/payroll/runs/${encodeURIComponent(id)}/retry`,
      jsonInit("POST", { idempotency_key: idempotencyKey }),
    ),
  /** Authenticated blob download; returns ok after triggering the browser save. */
  downloadArtifact: async (
    id: string,
  ): Promise<PayrollResult<{ filename: string }>> => {
    const send = () =>
      fetch(`${apiBaseUrl()}/api/v1/org/payroll/runs/${encodeURIComponent(id)}/artifact`, {
        headers: { ...authHeaders() },
      });
    try {
      let response = await send();
      if (response.status === 401) {
        try {
          await refreshAccessTokens();
          response = await send();
        } catch {
          // keep the 401 response
        }
      }
      if (!response.ok) {
        const body: unknown = await response.json().catch(() => null);
        return {
          ok: false,
          status: response.status,
          forbidden: response.status === 403,
          message: errorMessage(body, `The artifact could not be downloaded (${response.status}).`),
        };
      }
      const disposition = response.headers.get("content-disposition") ?? "";
      const match = /filename="?([^";]+)"?/.exec(disposition);
      const filename = match?.[1] ?? `payroll-${id}.csv`;
      if (typeof URL.createObjectURL === "function") {
        const blob = await response.blob();
        const href = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = href;
        a.download = filename;
        document.body.appendChild(a);
        a.click();
        a.remove();
        URL.revokeObjectURL(href);
      }
      return { ok: true, data: { filename }, status: 200 };
    } catch {
      return {
        ok: false,
        status: 0,
        forbidden: false,
        message: "The artifact could not be downloaded — check the connection and try again.",
      };
    }
  },
};
