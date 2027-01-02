// Integration tests: /settings/esign — permission gating, write-only
// credentials, connection lifecycle controls, webhook URL shown once, export
// policy toggle and typed server errors.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import EsignSettingsPage from "../../app/settings/esign/page";
import { AuthProvider } from "../../lib/api";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/settings/esign",
}));

const OWNER_ME = { ...ME_FIXTURE, permissions: ["esign:read", "esign:manage"] };
const READER_ME = { ...ME_FIXTURE, permissions: ["esign:read"] };
const MEMBER_ME = { ...ME_FIXTURE, permissions: ["tickets:view"] };

const CONN_ID = "98000000-0000-4000-8000-000000000001";
const CONN_ID_2 = "98000000-0000-4000-8000-000000000002";

const PROVIDERS = {
  providers: [
    {
      key: "dropbox_sign",
      display_name: "Dropbox Sign",
      description: "Send a PDF snapshot for signature through Dropbox Sign.",
      setup_guidance: "Copy the API key and event hash key from Dropbox Sign.",
      provider_boundary: "Dropbox Sign captures signatures and owns the envelope.",
      secret_fields: [
        {
          name: "api_key",
          label: "API key",
          required: true,
          profile: "dropbox_sign",
          injection: "basic",
          header_name: null,
        },
        {
          name: "webhook_secret",
          label: "Event hash key",
          required: true,
          profile: "dropbox_sign_webhook",
          injection: null,
          header_name: null,
        },
      ],
      supports_connection_test: true,
      supports_webhook: true,
      bundled: true,
    },
  ],
};

function connection(over: Record<string, unknown> = {}) {
  return {
    id: CONN_ID,
    provider_key: "dropbox_sign",
    provider_name: "Dropbox Sign",
    provider_entry_key: "plugin.dropbox-sign.dropbox_sign",
    label: "Dropbox Sign — prod",
    base_url: null,
    settings: {},
    secrets_set: ["api_key", "webhook_secret"],
    secrets_configured: true,
    secrets_unreadable: false,
    status: "connected",
    status_detail: null,
    config_version: 1,
    tested_config_version: 1,
    retest_required: false,
    enabled: true,
    webhook_token_configured: true,
    webhook_token_rotated_at: "2026-12-29T10:00:00Z",
    last_tested_at: "2026-12-29T10:00:00Z",
    created_by: null,
    created_at: "2026-12-29T09:00:00Z",
    updated_at: "2026-12-29T10:00:00Z",
    ...over,
  };
}

let mock: MockApi;

beforeEach(() => {
  cleanup();
  window.localStorage.clear();
  seedAuthTokens();
});

function renderPage() {
  render(
    <AuthProvider>
      <EsignSettingsPage />
    </AuthProvider>,
  );
}

function setupApi(
  me: typeof OWNER_ME,
  connections: ReturnType<typeof connection>[] = [connection()],
  exportEnabled = false,
) {
  mock = new MockApi();
  mock
    .on("GET", "/api/v1/me", () => ({ json: me }))
    .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
    .on("GET", "/api/v1/esign/connections", () => ({ json: connections }))
    .on("GET", "/api/v1/esign/export-settings", () => ({
      json: { key: "esign.export_signed_copies", enabled: exportEnabled },
    }));
}

describe("/settings/esign", () => {
  it("member without esign permissions gets an honest gated state and no fetches", async () => {
    setupApi(MEMBER_ME as typeof OWNER_ME);
    mock.install();
    renderPage();
    expect(await screen.findByTestId("settings-not-available")).toHaveTextContent(
      /esign:read permission/,
    );
    expect(mock.callsTo("GET", "/api/v1/esign/providers")).toHaveLength(0);
    expect(screen.queryByTestId("esign-create")).toBeNull();
  });

  it("owner creates a connection with write-only credentials and the secret is never shown again", async () => {
    const connections: ReturnType<typeof connection>[] = [];
    setupApi(OWNER_ME, connections);
    mock.on("POST", "/api/v1/esign/connections", ({ body }) => {
      const parsed = body as Record<string, unknown>;
      const created = connection({
        id: CONN_ID_2,
        label: String(parsed.label),
        status: "unconfigured",
        tested_config_version: null,
        retest_required: true,
        enabled: false,
        webhook_token_configured: false,
        webhook_token_rotated_at: null,
        last_tested_at: null,
      });
      connections.push(created);
      return { json: created };
    });
    mock.install();
    renderPage();
    expect(await screen.findByTestId("esign-create-card")).toBeInTheDocument();
    fireEvent.change(screen.getByTestId("esign-label"), {
      target: { value: "Dropbox Sign — sandbox" },
    });
    fireEvent.click(screen.getByTestId("esign-test-mode"));
    fireEvent.change(screen.getByTestId("esign-secret-api_key"), {
      target: { value: "sk-live-secret" },
    });
    fireEvent.change(screen.getByTestId("esign-secret-webhook_secret"), {
      target: { value: "whsec-secret" },
    });
    fireEvent.click(screen.getByTestId("esign-create"));
    expect(await screen.findByTestId(`esign-connection-${CONN_ID_2}`)).toHaveTextContent(
      "Dropbox Sign — sandbox",
    );
    const body = mock.lastBody<Record<string, unknown>>("POST", "/api/v1/esign/connections");
    expect(body.provider_key).toBe("dropbox_sign");
    expect(body.settings).toEqual({ test_mode: true });
    expect(body.secrets).toEqual([
      { name: "api_key", value: "sk-live-secret" },
      { name: "webhook_secret", value: "whsec-secret" },
    ]);
    expect(screen.getByTestId("esign-secret-api_key")).toHaveValue("");
    expect(screen.getByTestId("esign-secret-webhook_secret")).toHaveValue("");
    expect(document.body.textContent ?? "").not.toContain("sk-live-secret");
    expect(document.body.textContent ?? "").not.toContain("whsec-secret");
  });

  it("owner tests, rotates the webhook URL once, and sees typed failure detail", async () => {
    const connections = [connection({ webhook_token_configured: false, webhook_token_rotated_at: null })];
    setupApi(OWNER_ME, connections);
    mock
      .on("POST", `/api/v1/esign/connections/${CONN_ID}/test`, () => ({
        json: {
          connection: connection({ status: "error", tested_config_version: 1 }),
          result: {
            ok: false,
            account_label: null,
            detail: "auth_failed: API key rejected by Dropbox Sign",
            error_code: "auth_failed",
          },
        },
      }))
      .on("POST", `/api/v1/esign/connections/${CONN_ID}/rotate-webhook-token`, () => ({
        json: {
          connection_id: CONN_ID,
          webhook_path: `/api/v1/webhooks/esign/${"a".repeat(64)}`,
          token: "a".repeat(64),
          rotated_at: "2026-12-29T11:00:00Z",
        },
      }));
    mock.install();
    renderPage();
    fireEvent.click(await screen.findByTestId(`esign-test-${CONN_ID}`));
    expect(await screen.findByTestId(`esign-test-result-${CONN_ID}`)).toHaveTextContent(
      "API key rejected by Dropbox Sign",
    );
    fireEvent.click(screen.getByTestId(`esign-rotate-${CONN_ID}`));
    const webhookUrl = (await screen.findByTestId(
      `esign-webhook-url-${CONN_ID}`,
    )) as HTMLInputElement;
    expect(webhookUrl.value).toContain(`/api/v1/webhooks/esign/${"a".repeat(64)}`);
    expect(screen.getByTestId("esign-settings-notice")).toHaveTextContent(/shown once/i);
  });

  it("owner toggles the signed-copy export policy and every change is sent as a typed boolean", async () => {
    setupApi(OWNER_ME, [connection()], false);
    mock.on("PUT", "/api/v1/esign/export-settings", ({ body }) => ({
      json: {
        key: "esign.export_signed_copies",
        enabled: (body as { enabled: boolean }).enabled,
      },
    }));
    mock.install();
    renderPage();
    const toggle = await screen.findByTestId("esign-export-toggle");
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(screen.getByTestId("esign-export-policy")).toHaveTextContent("Off by default");
    fireEvent.click(toggle);
    expect(await screen.findByTestId("esign-settings-notice")).toHaveTextContent(
      /metadata and sha256 file references/i,
    );
    expect(mock.lastBody("PUT", "/api/v1/esign/export-settings")).toEqual({ enabled: true });
  });

  it("read-only esign:read member sees state but every write control is disabled with the reason", async () => {
    setupApi(READER_ME as typeof OWNER_ME);
    mock.install();
    renderPage();
    expect(await screen.findByTestId("esign-create-card")).toBeInTheDocument();
    expect(screen.getByTestId("esign-create")).toBeDisabled();
    expect(screen.getByTestId(`esign-test-${CONN_ID}`)).toBeDisabled();
    expect(screen.getByTestId("esign-export-toggle")).toBeDisabled();
    expect(screen.getByText(/esign:manage is required to add or change connections/)).toBeInTheDocument();
  });
});
