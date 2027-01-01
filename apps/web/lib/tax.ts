// Tax foundation wire types and fetch helpers for /settings/tax (issue 426).
// Keeps auth/refresh/error handling in one place while the generated SDK
// catches up with the new OpenAPI surface.

import { apiBaseUrl, authHeaders, refreshAccessTokens } from "./api";

export interface TaxResult<T> {
  ok: boolean;
  status: number;
  data: T | null;
  message: string;
}

function errorMessage(body: unknown, fallback: string): string {
  if (typeof body === "object" && body !== null) {
    const record = body as Record<string, unknown>;
    const err = record.error;
    if (typeof err === "object" && err !== null) {
      const msg = (err as Record<string, unknown>).message;
      if (typeof msg === "string" && msg.length > 0) return msg;
    }
    if (typeof err === "string" && err.length > 0) return err;
  }
  return fallback;
}

async function taxRequest<T>(
  path: string,
  init: RequestInit = {},
): Promise<TaxResult<T>> {
  const send = () => {
    const headers = new Headers(init.headers);
    for (const [k, v] of Object.entries(authHeaders())) headers.set(k, v);
    headers.set("accept", "application/json");
    return fetch(`${apiBaseUrl()}${path}`, { ...init, headers });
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
    try {
      body = await response.json();
    } catch {
      body = null;
    }
    if (!response.ok) {
      return {
        ok: false,
        status: response.status,
        data: null,
        message: errorMessage(body, `The request did not succeed (${response.status}).`),
      };
    }
    return { ok: true, status: response.status, data: body as T, message: "" };
  } catch {
    return {
      ok: false,
      status: 0,
      data: null,
      message: "The tax service could not be reached — check the connection and try again.",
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

export function newTaxKey(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `tax-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export const taxApi = {
  orgProfile: () => taxRequest<Record<string, unknown>>("/api/v1/tax/org-profile"),
  updateOrgProfile: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/org-profile", jsonInit("PATCH", body)),
  registrations: () => taxRequest<{ items: Record<string, unknown>[] }>("/api/v1/tax/registrations"),
  upsertRegistration: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/registrations", jsonInit("POST", body)),
  nexus: () => taxRequest<{ items: Record<string, unknown>[] }>("/api/v1/tax/nexus"),
  upsertNexus: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/nexus", jsonInit("POST", body)),
  clientProfile: (clientId: string) =>
    taxRequest<{ profile: Record<string, unknown> | null }>(
      `/api/v1/tax/clients/${encodeURIComponent(clientId)}/profile`,
    ),
  saveClientProfile: (clientId: string, body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/clients/${encodeURIComponent(clientId)}/profile`,
      jsonInit("PUT", body),
    ),
  vendorProfile: (vendorId: string) =>
    taxRequest<{ profile: Record<string, unknown> | null }>(
      `/api/v1/tax/vendors/${encodeURIComponent(vendorId)}/profile`,
    ),
  saveVendorProfile: (vendorId: string, body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/vendors/${encodeURIComponent(vendorId)}/profile`,
      jsonInit("PUT", body),
    ),
  exemptions: (clientId?: string) =>
    taxRequest<{ items: Record<string, unknown>[] }>(
      `/api/v1/tax/exemptions${clientId ? `?client_id=${encodeURIComponent(clientId)}` : ""}`,
    ),
  createExemption: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/exemptions", jsonInit("POST", body)),
  verifyExemption: (id: string, body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/exemptions/${encodeURIComponent(id)}/verify`,
      jsonInit("POST", body),
    ),
  voidExemption: (id: string, body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/exemptions/${encodeURIComponent(id)}/void`,
      jsonInit("POST", body),
    ),
  uploadExemptionAttachment: async (id: string, file: File) => {
    const send = () => {
      const headers = new Headers();
      for (const [k, v] of Object.entries(authHeaders())) headers.set(k, v);
      headers.set("content-type", file.type || "application/octet-stream");
      const asciiName =
        file.name.replace(/[^\x20-\x7E]/g, "_").replace(/["\\]/g, "_") || "certificate";
      headers.set("x-filename", asciiName);
      return fetch(
        `${apiBaseUrl()}/api/v1/tax/exemptions/${encodeURIComponent(id)}/attachment`,
        { method: "POST", headers, body: file },
      );
    };
    try {
      let response = await send();
      if (response.status === 401) {
        await refreshAccessTokens();
        response = await send();
      }
      const body = await response.json().catch(() => null);
      if (!response.ok) {
        return {
          ok: false,
          status: response.status,
          data: null,
          message: errorMessage(body, `Upload refused (${response.status}).`),
        };
      }
      return { ok: true, status: response.status, data: body, message: "" };
    } catch {
      return { ok: false, status: 0, data: null, message: "The upload could not be reached." };
    }
  },
  codes: () => taxRequest<{ items: Record<string, unknown>[] }>("/api/v1/tax/codes"),
  starterCodes: () => taxRequest<{ items: Record<string, unknown>[] }>("/api/v1/tax/starter-codes"),
  upsertCode: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/codes", jsonInit("POST", body)),
  copyStarterCode: (code: string, key: string) =>
    taxRequest<Record<string, unknown>>(
      "/api/v1/tax/codes/from-starter",
      jsonInit("POST", { code, idempotency_key: key }),
    ),
  retireCode: (id: string, key: string) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/codes/${encodeURIComponent(id)}/retire`,
      jsonInit("POST", { idempotency_key: key }),
    ),
  mappings: (id: string) =>
    taxRequest<{ items: Record<string, unknown>[] }>(
      `/api/v1/tax/codes/${encodeURIComponent(id)}/mappings`,
    ),
  saveMapping: (id: string, body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/codes/${encodeURIComponent(id)}/mappings`,
      jsonInit("PUT", body),
    ),
  starterReleases: () =>
    taxRequest<{ items: Record<string, unknown>[] }>("/api/v1/tax/starter-releases"),
  releases: () =>
    taxRequest<{ items: Record<string, unknown>[]; selected_release_id: string | null }>(
      "/api/v1/tax/releases",
    ),
  release: (id: string) =>
    taxRequest<{
      release: Record<string, unknown>;
      rules: Record<string, unknown>[];
      rates: Record<string, unknown>[];
    }>(`/api/v1/tax/releases/${encodeURIComponent(id)}`),
  createRelease: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/releases", jsonInit("POST", body)),
  updateRelease: (id: string, body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/releases/${encodeURIComponent(id)}`,
      jsonInit("PATCH", body),
    ),
  copyStarterRelease: (starterKey: string, label: string | null, key: string) =>
    taxRequest<Record<string, unknown>>(
      "/api/v1/tax/releases/from-starter",
      jsonInit("POST", { starter_key: starterKey, label, idempotency_key: key }),
    ),
  publishRelease: (id: string, key: string) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/releases/${encodeURIComponent(id)}/publish`,
      jsonInit("POST", { idempotency_key: key }),
    ),
  activateRelease: (id: string, key: string) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/releases/${encodeURIComponent(id)}/activate`,
      jsonInit("POST", { idempotency_key: key }),
    ),
  retireRelease: (id: string, key: string) =>
    taxRequest<Record<string, unknown>>(
      `/api/v1/tax/releases/${encodeURIComponent(id)}/retire`,
      jsonInit("POST", { idempotency_key: key }),
    ),
  calculate: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/calculate", jsonInit("POST", body)),
  validateTaxId: (body: Record<string, unknown>) =>
    taxRequest<Record<string, unknown>>("/api/v1/tax/validate-tax-id", jsonInit("POST", body)),
};
