// Certificate lifecycle wire types and the manual fetch helpers shared by the
// /settings/certificates page and the shell banner.
//
// Purpose: mirror the backend `routes/certificates.rs` DTOs without waiting on
// generated SDK types for the new surface, and keep one place that knows how
// to read the status, POST an idempotent action, and recognize the privileged
// install-admin role. The backend is authoritative for authz and redaction;
// this module only orders the calls.
//
// Non-purpose: no certificate parsing and no secret handling. The payload
// never carries private key material.

import { api, apiBaseUrl, authHeaders, saveTokens, type Me } from "./api";

export type CertificateLifecycleState =
  | "healthy"
  | "warning"
  | "failure"
  | "not_configured";

export interface CertificateIssuerView {
  mode: string;
  managed_locally: boolean;
  actions_enabled: boolean;
  refusal_reason: string | null;
}

export interface CertificateAuthorityView {
  present: boolean;
  fingerprint_sha256: string | null;
  subject: string | null;
  not_before: string | null;
  not_after: string | null;
  days_remaining: number | null;
  expired: boolean;
  not_yet_valid: boolean;
  key_matches_cert: boolean;
  previous_fingerprints: string[];
  severity: string;
  error: string | null;
}

export interface CertificateBundleView {
  present: boolean;
  ok: boolean;
  carries_ca: boolean;
  carries_previous_ca: boolean;
  error: string | null;
}

export interface CertificateLeafView {
  service: string;
  affected_link: string;
  endpoint: string | null;
  apply_action: string;
  apply_service: string | null;
  copy_oneshot: string | null;
  present: boolean;
  key_present: boolean;
  key_matches_cert: boolean;
  subject: string | null;
  dns_names: string[];
  expected_dns_names: string[];
  missing_dns_names: string[];
  extra_dns_names: string[];
  drift: boolean;
  not_before: string | null;
  not_after: string | null;
  days_remaining: number | null;
  expired: boolean;
  not_yet_valid: boolean;
  verifies_against_ca: boolean;
  fingerprint_sha256: string | null;
  severity: string;
  error: string | null;
  recommended_action: string;
}

export interface CertificateRolloverView {
  state: string;
  old_fingerprint: string | null;
  new_fingerprint: string | null;
  staged_at: string | null;
  commit_after: string | null;
  committed_at: string | null;
  due: boolean;
}

export interface CertificateScheduleView {
  schedule: string;
  runner: string;
  command: string;
}

export interface CertificateRenewalView {
  last_run: string;
  result: string;
  summary: string;
  renewed: boolean;
  ca_committed: boolean;
}

export interface CertificateApplyStateView {
  active_generation: string | null;
  services_applied_generation: string | null;
  applied: boolean;
  pending_apply: boolean;
}

export interface CertificateRecommendedAction {
  action: string;
  summary: string;
  command: string | null;
}

export interface CertificateLifecycleView {
  org_id: string;
  generated_at: string;
  state: CertificateLifecycleState;
  ok: boolean;
  has_warnings: boolean;
  issuer: CertificateIssuerView;
  ca: CertificateAuthorityView;
  bundle: CertificateBundleView;
  leaves: CertificateLeafView[];
  rollover: CertificateRolloverView;
  schedule: CertificateScheduleView | null;
  last_renewal: CertificateRenewalView | null;
  last_apply: CertificateApplyStateView;
  problems: string[];
  recommended_action: CertificateRecommendedAction;
  docs_url: string;
}

export type CertificateActionKind =
  | "renew"
  | "rotate"
  | "apply"
  | "stage_ca_rollover"
  | "commit_ca_rollover"
  | "backup"
  | "restore";

export interface CertificateActionResponse {
  org_id: string;
  action: CertificateActionKind;
  status: "completed" | "requested";
  accepted: boolean;
  summary: string;
  command: string | null;
  generation: string | null;
  renewed: boolean | null;
  reasons: string[];
  leaves: string[];
  ca_committed: boolean;
  mutation: { seq: number; version: number; idempotency_key: string | null } | null;
}

export type CertificateStatusResult =
  | { kind: "ok"; view: CertificateLifecycleView }
  | { kind: "forbidden" }
  | { kind: "error"; message: string };

/** The privileged certificate-lifecycle gate, matching the API's
 *  `Principal::is_owner_or_admin`: builtin Owner/Admin role keys only, never a
 *  custom role that happens to hold `special:manage_users`. */
export function isCertificateAdmin(me: Me | null): boolean {
  return (me?.roles ?? []).some((role) => role === "owner" || role === "admin");
}

async function fetchWithAuthRetry(
  url: string,
  init: RequestInit,
  headers: Record<string, string>,
): Promise<Response> {
  const send = () =>
    fetch(url, { ...init, headers: { ...authHeaders(), ...headers } });
  let response = await send();
  if (response.status !== 401) return response;
  try {
    const tokens = await api.refresh();
    saveTokens(tokens);
  } catch {
    return response;
  }
  return send();
}

export async function fetchCertificateStatus(): Promise<CertificateStatusResult> {
  try {
    const response = await fetchWithAuthRetry(
      `${apiBaseUrl()}/api/v1/settings/certificates`,
      { cache: "no-store" },
      { accept: "application/json" },
    );
    if (response.status === 403) return { kind: "forbidden" };
    if (!response.ok) {
      return {
        kind: "error",
        message: `Certificate health could not be loaded (${response.status}).`,
      };
    }
    return { kind: "ok", view: (await response.json()) as CertificateLifecycleView };
  } catch {
    return {
      kind: "error",
      message: "Certificate health could not be loaded — check the connection and try again.",
    };
  }
}

function actionErrorText(body: unknown, fallback: string): string {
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

/** Posts one lifecycle action with a caller-supplied idempotency key so a
 *  retry never double-applies. */
export async function postCertificateAction(
  orgId: string,
  action: CertificateActionKind,
  idempotencyKey: string,
  options: { withinDays?: number; overlapDays?: number; force?: boolean } = {},
): Promise<{ ok: true; result: CertificateActionResponse } | { ok: false; message: string }> {
  try {
    const response = await fetchWithAuthRetry(
      `${apiBaseUrl()}/api/v1/orgs/${encodeURIComponent(orgId)}/certificates/actions`,
      {
        method: "POST",
        body: JSON.stringify({
          action,
          within_days: options.withinDays,
          overlap_days: options.overlapDays,
          force: options.force,
        }),
      },
      {
        "content-type": "application/json",
        "idempotency-key": idempotencyKey,
      },
    );
    const body: unknown = await response.json().catch(() => null);
    if (!response.ok) {
      return {
        ok: false,
        message: actionErrorText(body, `The action did not run (${response.status}).`),
      };
    }
    return { ok: true, result: body as CertificateActionResponse };
  } catch {
    return { ok: false, message: "The action could not be reached — check the connection and try again." };
  }
}

/** Stable signature of the health condition, used to remember a dismissal
 *  without remembering a stale failure that has since changed. */
export function certificateConditionSignature(view: CertificateLifecycleView): string {
  return `${view.state}:${view.recommended_action.action}:${view.problems.join("|")}`;
}
