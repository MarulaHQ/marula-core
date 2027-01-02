// E-signature wire types and manual fetch helpers for /settings/esign, the
// send dialog and the request status panel.
//
// Purpose: mirror the backend e-signature DTOs and keep auth/refresh/error
// handling in one place, like lib/payroll.ts. The backend stays authoritative
// for authorization, credential sealing and validation; this module never
// holds a credential value past the submit call that sends it.
//
// Boundary: Marula snapshots a PDF, asks the provider plugin to send it and
// records the provider's status. The provider captures the signature, sends
// signer mail and owns the legal envelope. A provider callback never changes a
// quote or contract status on its own.

import { apiBaseUrl, authHeaders, refreshAccessTokens } from "./api";

/** Server-matched input limits (crates/core-esign/src/model.rs and core-api). */
export const ESIGN_LIMITS = {
  maxRecipients: 10,
  subjectChars: 200,
  messageChars: 2000,
  recipientNameChars: 200,
  emailChars: 254,
  filenameChars: 255,
  snapshotBytes: 16 * 1024 * 1024,
  labelChars: 120,
  secretValueChars: 4096,
  baseUrlChars: 2048,
} as const;

export type EsignRequestStatus =
  | "created"
  | "sent"
  | "viewed"
  | "signed"
  | "declined"
  | "voided"
  | "expired"
  | "error"
  | "submission_uncertain";

export type EsignRecipientStatus = "pending" | "sent" | "viewed" | "signed" | "declined";

export interface EsignSecretFieldView {
  name: string;
  label: string;
  required: boolean;
  profile: string;
  injection: "raw" | "bearer" | "basic" | null;
  header_name: string | null;
}

export interface EsignProviderView {
  key: string;
  display_name: string;
  description: string;
  setup_guidance: string;
  provider_boundary: string;
  secret_fields: EsignSecretFieldView[];
  supports_connection_test: boolean;
  supports_webhook: boolean;
  bundled: boolean;
}

export interface EsignConnectionView {
  id: string;
  provider_key: string;
  provider_name: string;
  provider_entry_key: string;
  label: string;
  base_url: string | null;
  settings: Record<string, unknown>;
  secrets_set: string[];
  secrets_configured: boolean;
  secrets_unreadable: boolean;
  status: "unconfigured" | "connected" | "error" | string;
  status_detail: string | null;
  config_version: number;
  tested_config_version: number | null;
  retest_required: boolean;
  enabled: boolean;
  webhook_token_configured: boolean;
  webhook_token_rotated_at: string | null;
  last_tested_at: string | null;
  created_by: string | null;
  created_at: string;
  updated_at: string;
}

export interface EsignConnectionTestResponse {
  connection: EsignConnectionView;
  result: {
    ok: boolean;
    account_label: string | null;
    detail: string | null;
    error_code: string | null;
  };
}

export interface EsignWebhookTokenResponse {
  connection_id: string;
  webhook_path: string;
  token: string;
  rotated_at: string;
}

export interface EsignTempUploadView {
  id: string;
  filename: string;
  size_bytes: number;
  sha256: string;
  scan_status: "clean" | "skipped" | string;
  expires_at: string;
}

export interface EsignRecipientInput {
  name: string;
  email: string;
  role: "signer" | "cc";
  routing_order: number;
}

export interface EsignSourceInput {
  kind: "document_attachment" | "temp_upload";
  document_id?: string | null;
  attachment_id?: string | null;
  temp_upload_id?: string | null;
}

export interface EsignCreateRequest {
  connection_id: string;
  source: EsignSourceInput;
  subject: string;
  message?: string;
  recipients: EsignRecipientInput[];
  client_id?: string | null;
  quote_id?: string | null;
  contract_id?: string | null;
  idempotency_key?: string | null;
  send_now?: boolean;
}

export interface EsignRecipientView {
  id: string;
  name: string;
  email: string;
  role: "signer" | "cc";
  routing_order: number;
  status: EsignRecipientStatus;
  sent_at: string | null;
  viewed_at: string | null;
  signed_at: string | null;
  declined_at: string | null;
}

export interface EsignFileView {
  id: string;
  kind: "snapshot" | "signed_pdf" | "certificate";
  filename: string;
  content_type: string;
  size_bytes: number;
  sha256: string;
  created_at: string;
}

export interface EsignEventView {
  id: string;
  event_type: string;
  source: string;
  status: string | null;
  conflict: boolean;
  detail: Record<string, unknown>;
  actor_user_id: string | null;
  occurred_at: string;
}

export interface EsignRequestSummary {
  id: string;
  connection_id: string;
  provider_key: string;
  status: EsignRequestStatus;
  subject: string;
  snapshot_filename: string;
  snapshot_sha256: string;
  snapshot_size_bytes: number;
  source_kind: string;
  source_document_id: string | null;
  source_document_attachment_id: string | null;
  client_id: string | null;
  quote_id: string | null;
  contract_id: string | null;
  provider_envelope_id: string | null;
  signed_copy_available: boolean;
  certificate_available: boolean;
  error_code: string | null;
  error_detail: string | null;
  void_reason: string | null;
  resend_count: number;
  sent_at: string | null;
  viewed_at: string | null;
  signed_at: string | null;
  declined_at: string | null;
  voided_at: string | null;
  expired_at: string | null;
  error_at: string | null;
  submission_uncertain_at: string | null;
  created_by: string | null;
  created_at: string;
  updated_at: string;
}

export interface EsignRequestDetail extends EsignRequestSummary {
  message: string;
  recipients: EsignRecipientView[];
  files: EsignFileView[];
  events: EsignEventView[];
}

export interface EsignRequestList {
  requests: EsignRequestSummary[];
}

export interface EsignExportSettingView {
  key: string;
  enabled: boolean;
}

export interface EsignConnectionInput {
  provider_key: string;
  label: string;
  base_url?: string | null;
  settings?: Record<string, unknown>;
  secrets?: { name: string; value: string }[];
}

export interface EsignConnectionPatch {
  label?: string;
  base_url?: string | null;
  settings?: Record<string, unknown>;
  secrets?: { name: string; value: string }[];
}

export type EsignResult<T> =
  | { ok: true; data: T; status: number }
  | { ok: false; status: number; message: string; forbidden: boolean; reason?: string };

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

function errorReason(body: unknown): string | undefined {
  if (typeof body !== "object" || body === null) return undefined;
  const error = (body as Record<string, unknown>).error;
  if (typeof error !== "object" || error === null) return undefined;
  const reason = (error as Record<string, unknown>).reason;
  return typeof reason === "string" && reason.length > 0 ? reason : undefined;
}

async function request<T>(
  path: string,
  init: RequestInit = {},
  headers: Record<string, string> = {},
): Promise<EsignResult<T>> {
  const send = () => {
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
    if (response.status === 204 || response.status === 205) {
      return { ok: true, data: null as T, status: response.status };
    }
    let body: unknown = null;
    try {
      body = await response.json();
    } catch {
      if (response.ok) {
        return {
          ok: false,
          status: 0,
          forbidden: false,
          message:
            "The e-signature response was interrupted — check the request list before trying again.",
        };
      }
    }
    if (!response.ok) {
      const reason = errorReason(body);
      return {
        ok: false,
        status: response.status,
        forbidden: response.status === 403,
        message: errorMessage(body, `The request did not succeed (${response.status}).`),
        ...(reason !== undefined ? { reason } : {}),
      };
    }
    return { ok: true, data: body as T, status: response.status };
  } catch {
    return {
      ok: false,
      status: 0,
      forbidden: false,
      message: "The e-signature service could not be reached — check the connection and try again.",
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

export function newEsignKey(prefix = "esign"): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `${prefix}-${crypto.randomUUID()}`;
  }
  return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

function filenameFromDisposition(response: Response, fallback: string): string {
  const header = response.headers.get("content-disposition") ?? "";
  const match = /filename="([^"]+)"/.exec(header);
  return match?.[1] ?? fallback;
}

function saveBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.click();
  URL.revokeObjectURL(url);
}

export const esignApi = {
  listProviders(): Promise<EsignResult<{ providers: EsignProviderView[] }>> {
    return request("/api/v1/esign/providers");
  },
  listConnections(): Promise<EsignResult<EsignConnectionView[]>> {
    return request("/api/v1/esign/connections");
  },
  createConnection(input: EsignConnectionInput): Promise<EsignResult<EsignConnectionView>> {
    return request("/api/v1/esign/connections", jsonInit("POST", input));
  },
  updateConnection(
    id: string,
    patch: EsignConnectionPatch,
  ): Promise<EsignResult<EsignConnectionView>> {
    return request(`/api/v1/esign/connections/${encodeURIComponent(id)}`, jsonInit("PATCH", patch));
  },
  deleteConnection(id: string): Promise<EsignResult<{ deleted: boolean }>> {
    return request(`/api/v1/esign/connections/${encodeURIComponent(id)}`, { method: "DELETE" });
  },
  testConnection(id: string): Promise<EsignResult<EsignConnectionTestResponse>> {
    return request(`/api/v1/esign/connections/${encodeURIComponent(id)}/test`, { method: "POST" });
  },
  enableConnection(id: string): Promise<EsignResult<EsignConnectionView>> {
    return request(`/api/v1/esign/connections/${encodeURIComponent(id)}/enable`, {
      method: "POST",
    });
  },
  disableConnection(id: string): Promise<EsignResult<EsignConnectionView>> {
    return request(`/api/v1/esign/connections/${encodeURIComponent(id)}/disable`, {
      method: "POST",
    });
  },
  rotateWebhookToken(id: string): Promise<EsignResult<EsignWebhookTokenResponse>> {
    return request(`/api/v1/esign/connections/${encodeURIComponent(id)}/rotate-webhook-token`, {
      method: "POST",
    });
  },
  getExportSetting(): Promise<EsignResult<EsignExportSettingView>> {
    return request("/api/v1/esign/export-settings");
  },
  updateExportSetting(enabled: boolean): Promise<EsignResult<EsignExportSettingView>> {
    return request("/api/v1/esign/export-settings", jsonInit("PUT", { enabled }));
  },
  async uploadTempPdf(file: File): Promise<EsignResult<EsignTempUploadView>> {
    const send = () => {
      const headers = new Headers(authHeaders());
      const asciiName =
        file.name.replace(/[^\x20-\x7E]/g, "_").replace(/["\\]/g, "_") || "document.pdf";
      headers.set("content-type", "application/pdf");
      headers.set("x-filename", asciiName);
      headers.set("accept", "application/json");
      return fetch(`${apiBaseUrl()}/api/v1/esign/uploads`, {
        method: "POST",
        headers,
        body: file,
      });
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
      let body: unknown = null;
      let parsed = false;
      try {
        body = await response.json();
        parsed = true;
      } catch {
        // handled below: a successful status without readable JSON is a failure
      }
      if (!response.ok) {
        return {
          ok: false,
          status: response.status,
          forbidden: response.status === 403,
          message: errorMessage(body, `The PDF upload was rejected (${response.status}).`),
        };
      }
      if (!parsed || body === null || typeof body !== "object") {
        return {
          ok: false,
          status: response.status,
          forbidden: false,
          message: "The PDF upload response could not be read. Try again.",
        };
      }
      return { ok: true, data: body as EsignTempUploadView, status: response.status };
    } catch {
      return {
        ok: false,
        status: 0,
        forbidden: false,
        message: "The PDF could not be uploaded — check the connection and try again.",
      };
    }
  },
  createRequest(body: EsignCreateRequest): Promise<EsignResult<EsignRequestDetail>> {
    return request("/api/v1/esign/requests", jsonInit("POST", body));
  },
  listRequests(query: {
    document_id?: string;
    quote_id?: string;
    contract_id?: string;
    client_id?: string;
    limit?: number;
  }): Promise<EsignResult<EsignRequestList>> {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined && value !== null && value !== "") params.set(key, String(value));
    }
    const suffix = params.toString() === "" ? "" : `?${params.toString()}`;
    return request(`/api/v1/esign/requests${suffix}`);
  },
  getRequest(id: string): Promise<EsignResult<EsignRequestDetail>> {
    return request(`/api/v1/esign/requests/${encodeURIComponent(id)}`);
  },
  voidRequest(id: string, reason?: string): Promise<EsignResult<EsignRequestDetail>> {
    return request(
      `/api/v1/esign/requests/${encodeURIComponent(id)}/void`,
      jsonInit("POST", { reason: reason ?? null }),
    );
  },
  resendRequest(id: string): Promise<EsignResult<EsignRequestDetail>> {
    return request(`/api/v1/esign/requests/${encodeURIComponent(id)}/resend`, { method: "POST" });
  },
  syncRequest(id: string): Promise<EsignResult<EsignRequestDetail>> {
    return request(`/api/v1/esign/requests/${encodeURIComponent(id)}/sync`, { method: "POST" });
  },
  async downloadRequestFile(
    requestId: string,
    kind: "snapshot" | "signed_pdf" | "certificate",
    fallbackFilename: string,
  ): Promise<void> {
    const url = `${apiBaseUrl()}/api/v1/esign/requests/${encodeURIComponent(requestId)}/files/${kind}`;
    const send = () => fetch(url, { headers: authHeaders() });
    let response = await send();
    if (response.status === 401) {
      try {
        await refreshAccessTokens();
        response = await send();
      } catch {
        // fall through
      }
    }
    if (!response.ok) {
      let message = `Download failed (${response.status}).`;
      try {
        message = errorMessage(await response.json(), message);
      } catch {
        // keep generic
      }
      throw new Error(message);
    }
    saveBlob(await response.blob(), filenameFromDisposition(response, fallbackFilename));
  },
};

/** Human label for a request status square on the panel and portal. */
export function esignStatusLabel(status: string): string {
  switch (status) {
    case "created":
      return "Not sent yet";
    case "sent":
      return "Sent for signature";
    case "viewed":
      return "Viewed";
    case "signed":
      return "Signed";
    case "declined":
      return "Declined";
    case "voided":
      return "Voided";
    case "expired":
      return "Expired";
    case "error":
      return "Could not send";
    case "submission_uncertain":
      return "Send outcome unknown";
    default:
      return status;
  }
}

/** The status-pair sentence: the reason and the next step, never bare "error". */
export function esignStatusCopy(
  request: Pick<
    EsignRequestSummary,
    "status" | "error_code" | "error_detail" | "signed_copy_available" | "certificate_available"
  >,
): string {
  switch (request.status) {
    case "created":
      return "The PDF is snapshotted. The provider has not accepted the envelope yet.";
    case "sent":
      return "The provider sent the signing link to the signers. Status updates arrive from its callback or a manual sync.";
    case "viewed":
      return "A signer opened the document. Nothing else is needed until everyone finishes.";
    case "signed":
      return request.signed_copy_available
        ? "Every signer finished. The signed copy is stored and ready to download."
        : "Every signer finished. The signed copy is still being fetched or is held for review — sync again or check the timeline.";
    case "declined":
      return "A signer declined. Nothing is retried automatically; send a new request if you want to try again.";
    case "voided":
      return "This request was voided. No further signatures will be collected.";
    case "expired":
      return "The provider expired this envelope. Send a new request to collect signatures again.";
    case "error":
      return request.error_detail
        ? `The provider did not accept the request: ${request.error_detail}`
        : `The provider did not accept the request (${request.error_code ?? "unknown error"}).`;
    case "submission_uncertain":
      return "The send timed out with an unknown outcome. Marula will not retry creating the envelope automatically — check the provider before sending again.";
    default:
      return "Status unavailable.";
  }
}
