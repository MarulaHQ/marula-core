// Flow 30 — E-signature admin setup and send-dialog states (issue #406).
//
// One Playwright flow in both themes: the bundled Dropbox Sign provider is
// listed, a connection can be saved with write-only credentials and a rotated
// webhook URL shown once, the signed-copy export policy toggles and restores,
// and the send dialog on a client record carries its typed states. No external
// provider call is made: the connection stays untested, which is the state the
// dialog must surface honestly.
//
// Order independence: stages its own connection with a unique label (removing
// a leftover E2E-labelled row from an interrupted run first), restores the
// export policy to its original value in `finally`, and deletes only the
// connection it created.
import { expect, test } from "../helpers/harness";
import { authedFetch } from "../helpers/api";

interface ConnectionView {
  id: string;
  provider_key: string;
  label: string;
  status: string;
  enabled: boolean;
  config_version: number;
  secrets_configured: boolean;
  webhook_token_configured: boolean;
}

interface ExportSettingView {
  enabled: boolean;
}

interface ProviderView {
  key: string;
  display_name: string;
  bundled: boolean;
}

interface ProviderCatalogView {
  providers: ProviderView[];
}

const E2E_PREFIX = "E2E esign ";

test("esign settings: connection setup, webhook rotation, export policy and send dialog states @surface:settings", async ({
  authedPage,
  ownerTokens,
}) => {
  const call = authedFetch(ownerTokens.access_token);
  const get = <T,>(path: string) => call<T>(path);
  const post = <T,>(path: string, body?: unknown) => call<T>(path, { method: "POST", body });
  const put = <T,>(path: string, body: unknown) => call<T>(path, { method: "PUT", body });
  const del = <T,>(path: string) => call<T>(path, { method: "DELETE" });

  const suffix = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  const label = `${E2E_PREFIX}${suffix}`;
  const dummyKey = `e2e-dummy-key-${suffix}`;
  const originalExport = await get<ExportSettingView>("/esign/export-settings");
  const providers = await get<ProviderCatalogView>("/esign/providers");
  const dropbox = providers.providers.find((p) => p.key === "dropbox_sign");
  expect(dropbox, "the bundled Dropbox Sign provider is listed").toBeTruthy();

  let createdId: string | null = null;
  // Clear a stale scratch connection left by an interrupted earlier run.
  const before = await get<ConnectionView[]>("/esign/connections");
  for (const row of before) {
    if (row.label.startsWith(E2E_PREFIX)) {
      try {
        await del(`/esign/connections/${row.id}`);
      } catch {
        // A row with request history stays; the flow then reuses it below.
      }
    }
  }
  const existing = await get<ConnectionView[]>("/esign/connections");

  try {
    await authedPage.goto("/settings/esign");
    await expect(authedPage.getByTestId("esign-create-card")).toBeVisible({ timeout: 30_000 });
    await expect(authedPage.getByTestId("esign-connections-card")).toBeVisible();
    await expect(authedPage.getByTestId("esign-export-policy")).toContainText(
      "Off by default",
    );
    await expect(authedPage.getByTestId("esign-export-toggle")).toBeVisible();

    // --- export policy round-trip -------------------------------------------
    const firstNotice = originalExport.enabled
      ? "Export bundles no longer include signature-request metadata."
      : "Export bundles will include signature-request metadata and sha256 file references.";
    await authedPage.getByTestId("esign-export-toggle").click();
    await expect(authedPage.getByTestId("esign-settings-notice")).toHaveText(firstNotice, {
      timeout: 20_000,
    });
    const toggled = await get<ExportSettingView>("/esign/export-settings");
    expect(toggled.enabled).toBe(!originalExport.enabled);
    await authedPage.getByTestId("esign-export-toggle").click();
    await expect(authedPage.getByTestId("esign-settings-notice")).toHaveText(
      originalExport.enabled
        ? "Export bundles will include signature-request metadata and sha256 file references."
        : "Export bundles no longer include signature-request metadata.",
      { timeout: 20_000 },
    );
    const restored = await get<ExportSettingView>("/esign/export-settings");
    expect(restored.enabled).toBe(originalExport.enabled);

    // --- create connection with write-only credentials ----------------------
    if (existing.length === 0) {
      await authedPage.getByTestId("esign-label").fill(label);
      await authedPage.getByTestId("esign-secret-api_key").fill(dummyKey);
      await authedPage.getByTestId("esign-secret-webhook_secret").fill(dummyKey);
      await authedPage.getByTestId("esign-test-mode").check();
      await authedPage.getByTestId("esign-create").click();
      await expect(authedPage.getByTestId("esign-settings-notice")).toHaveText(
        "Connection saved with write-only credentials. Run the connection test before enabling it.",
        { timeout: 20_000 },
      );
      const after = await get<ConnectionView[]>("/esign/connections");
      createdId = after.find((row) => row.label === label)?.id ?? null;
      expect(createdId, "the created connection is listed").toBeTruthy();

      const row = authedPage.getByTestId(`esign-connection-${createdId}`);
      await expect(row).toContainText(label);
      await expect(row).toContainText("Not tested");
      await expect(row).toContainText("Sending off");
      await expect(row).toContainText("config v1");
      await expect(row).toContainText("stored (api_key, webhook_secret)");
      await expect(row).toContainText("Test mode is on.");
      await expect(authedPage.getByText(dummyKey)).toHaveCount(0);

      // Configuration changes need a fresh test: enable is unavailable until
      // a successful test, and the webhook URL is shown once on rotation.
      await expect(authedPage.getByTestId(`esign-enable-${createdId}`)).toBeDisabled();
      await authedPage.getByTestId(`esign-rotate-${createdId}`).click();
      await expect(authedPage.getByTestId("esign-settings-notice")).toHaveText(
        "A new webhook URL was issued. Copy it now — the token is shown once and only its hash is stored.",
        { timeout: 20_000 },
      );
      const webhookUrl = authedPage.getByTestId(`esign-webhook-url-${createdId}`);
      await expect(webhookUrl).toBeVisible();
      await expect(webhookUrl).toHaveValue(/\/api\/v1\/webhooks\/esign\/[A-Za-z0-9_-]+$/);
      await expect(row).toContainText("Webhook token: configured");

      // The send dialog must surface the untested connection honestly.
      const clients = await get<{ id: string }[]>("/clients?limit=5");
      expect(clients.length, "the demo org has a client to mount the panel on").toBeGreaterThan(0);
      await authedPage.goto(`/clients/${clients[0].id}`);
      await expect(authedPage.getByTestId("esign-status-panel")).toBeVisible({
        timeout: 30_000,
      });
      await authedPage.getByTestId("esign-open-send").click();
      await expect(authedPage.getByTestId("esign-send-dialog")).toBeVisible();
      await expect(authedPage.getByTestId("esign-send-dialog")).toContainText(label);
      await expect(authedPage.getByTestId("esign-send-dialog")).toContainText("(not ready)");
      await expect(authedPage.getByTestId("esign-send-dialog")).toContainText(
        "This connection is disabled or not connected.",
      );
      await expect(authedPage.getByTestId("esign-send-submit")).toBeDisabled();
      // Close via Cancel; the dialog's close button is labelled.
      await authedPage.getByTestId("esign-send-dialog").getByRole("button", { name: "Cancel" }).click();
      await expect(authedPage.getByTestId("esign-send-dialog")).toHaveCount(0);
    } else {
      // Another connection already exists in the org: assert the page renders it
      // without mutating it, and the send dialog opens.
      const first = existing[0];
      await expect(authedPage.getByTestId(`esign-connection-${first.id}`)).toBeVisible();
      const clients = await get<{ id: string }[]>("/clients?limit=5");
      expect(clients.length, "the demo org has a client to mount the panel on").toBeGreaterThan(0);
      await authedPage.goto(`/clients/${clients[0].id}`);
      await expect(authedPage.getByTestId("esign-status-panel")).toBeVisible({
        timeout: 30_000,
      });
      await authedPage.getByTestId("esign-open-send").click();
      await expect(authedPage.getByTestId("esign-send-dialog")).toBeVisible();
      await expect(authedPage.getByTestId("esign-send-dialog")).toContainText(first.label);
    }

    // --- delete the scratch connection through the UI -----------------------
    if (createdId !== null) {
      await authedPage.goto("/settings/esign");
      await expect(authedPage.getByTestId(`esign-connection-${createdId}`)).toBeVisible({
        timeout: 30_000,
      });
      authedPage.once("dialog", (dialog) => void dialog.accept());
      await authedPage.getByTestId(`esign-delete-${createdId}`).click();
      await expect(authedPage.getByTestId("esign-settings-notice")).toHaveText(
        "Connection deleted.",
        { timeout: 20_000 },
      );
      await expect(authedPage.getByTestId(`esign-connection-${createdId}`)).toHaveCount(0);
      createdId = null;
    }
  } finally {
    try {
      const current = await get<ExportSettingView>("/esign/export-settings");
      if (current.enabled !== originalExport.enabled) {
        await put<ExportSettingView>("/esign/export-settings", {
          enabled: originalExport.enabled,
        });
      }
    } catch {
      // Best-effort restore; the next run also reads the current value first.
    }
    if (createdId !== null) {
      try {
        await del(`/esign/connections/${createdId}`);
      } catch {
        // Best-effort cleanup; the scratch label keeps reruns unique.
      }
    }
  }
});
