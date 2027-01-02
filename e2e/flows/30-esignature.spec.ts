// Flow 30 — E-signature admin setup and send-dialog states (issue #406).
//
// One Playwright flow in both themes: the bundled Dropbox Sign provider is
// listed, a connection can be saved with write-only credentials and a rotated
// webhook URL shown once, the signed-copy export policy toggles and restores,
// and the send dialog on a client record carries its typed states. No external
// provider call is made: the connection stays untested, which is the state the
// dialog must surface honestly.
//
// Order independence: registers a fresh isolated organization for this run so
// another connection in the demo org (one connection per provider per org)
// cannot skip connection setup, webhook rotation or disabled-send checks. The
// browser context is closed in `finally`; the export policy is restored there
// too, and the scratch connection is deleted through the UI.
import { expect, loginContext, seedAuth, test } from "../helpers/harness";
import { API_URL, WEB_URL, authedFetch } from "../helpers/api";
import { resetSurfacePrefs } from "../helpers/prefs";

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
  browser,
}, testInfo) => {
  const context = await browser.newContext({
    baseURL: WEB_URL,
    viewport: { width: 1440, height: 900 },
  });
  try {
    const suffix = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    const email = `e2e-esign-${suffix}@example.test`;
    const password = "demo-password-123";
    const registered = await context.request.post(`${API_URL}/api/v1/auth/register`, {
      data: {
        org_name: `E2E esign ${suffix}`,
        org_slug: `e2e-esign-${suffix}`,
        email,
        password,
        display_name: "E2E E-sign Owner",
      },
    });
    expect(registered.ok(), await registered.text()).toBeTruthy();
    const tokens = await loginContext(context, email);
    const call = authedFetch(tokens.access_token);
    await call("/settings/user", { method: "PUT", body: { key: "tours.disabled", value: true } });
    await resetSurfacePrefs(tokens.access_token);
    const page = await context.newPage();
    const projectName = testInfo.project.name;
    const theme = (
      projectName === "dark" || projectName.endsWith("-dark") ? "dark" : "light"
    ) as "light" | "dark";
    const preset = projectName.startsWith("warm-preset")
      ? "marula-warm"
      : projectName.startsWith("high-contrast-preset")
        ? "high_contrast"
        : null;
    await seedAuth(page, tokens, theme, preset);

    const get = <T,>(path: string) => call<T>(path);
    const post = <T,>(path: string, body?: unknown) => call<T>(path, { method: "POST", body });
    const put = <T,>(path: string, body: unknown) => call<T>(path, { method: "PUT", body });
    const del = <T,>(path: string) => call<T>(path, { method: "DELETE" });

    const label = `${E2E_PREFIX}${suffix}`;
    const dummyKey = `e2e-dummy-key-${suffix}`;
    const originalExport = await get<ExportSettingView>("/esign/export-settings");
    const providers = await get<ProviderCatalogView>("/esign/providers");
    const dropbox = providers.providers.find((p) => p.key === "dropbox_sign");
    expect(dropbox, "the bundled Dropbox Sign provider is listed").toBeTruthy();
    const existing = await get<ConnectionView[]>("/esign/connections");
    expect(existing, "the isolated organization starts with no e-sign connection").toEqual([]);
    const client = await post<{ id: string }>("/clients", {
      name: `E2E esign client ${suffix}`,
      idempotency_key: `e2e-esign-client-${suffix}`,
    });
    let createdId: string | null = null;

    try {
      await page.goto("/settings/esign");
      await expect(page.getByTestId("esign-create-card")).toBeVisible({ timeout: 30_000 });
      await expect(page.getByTestId("esign-connections-card")).toBeVisible();
      await expect(page.getByTestId("esign-export-policy")).toContainText("Off by default");
      await expect(page.getByTestId("esign-export-toggle")).toBeVisible();

      // --- export policy round-trip -------------------------------------------
      const firstNotice = originalExport.enabled
        ? "Export bundles no longer include signature-request metadata."
        : "Export bundles will include signature-request metadata and sha256 file references.";
      await page.getByTestId("esign-export-toggle").click();
      await expect(page.getByTestId("esign-settings-notice")).toHaveText(firstNotice, {
        timeout: 20_000,
      });
      const toggled = await get<ExportSettingView>("/esign/export-settings");
      expect(toggled.enabled).toBe(!originalExport.enabled);
      await page.getByTestId("esign-export-toggle").click();
      await expect(page.getByTestId("esign-settings-notice")).toHaveText(
        originalExport.enabled
          ? "Export bundles will include signature-request metadata and sha256 file references."
          : "Export bundles no longer include signature-request metadata.",
        { timeout: 20_000 },
      );
      const restored = await get<ExportSettingView>("/esign/export-settings");
      expect(restored.enabled).toBe(originalExport.enabled);

      // --- create connection with write-only credentials ----------------------
      await page.getByTestId("esign-label").fill(label);
      await page.getByTestId("esign-secret-api_key").fill(dummyKey);
      await page.getByTestId("esign-secret-webhook_secret").fill(dummyKey);
      await page.getByTestId("esign-test-mode").check();
      await page.getByTestId("esign-create").click();
      await expect(page.getByTestId("esign-settings-notice")).toHaveText(
        "Connection saved with write-only credentials. Run the connection test before enabling it.",
        { timeout: 20_000 },
      );
      const after = await get<ConnectionView[]>("/esign/connections");
      createdId = after.find((row) => row.label === label)?.id ?? null;
      expect(createdId, "the created connection is listed").toBeTruthy();

      const row = page.getByTestId(`esign-connection-${createdId}`);
      await expect(row).toContainText(label);
      await expect(row).toContainText("Not tested");
      await expect(row).toContainText("Sending off");
      await expect(row).toContainText("config v1");
      await expect(row).toContainText("stored (api_key, webhook_secret)");
      await expect(row).toContainText("Test mode is on.");
      await expect(page.getByText(dummyKey)).toHaveCount(0);

      // Configuration changes need a fresh test: enable is unavailable until
      // a successful test, and the webhook URL is shown once on rotation.
      await expect(page.getByTestId(`esign-enable-${createdId}`)).toBeDisabled();
      await page.getByTestId(`esign-rotate-${createdId}`).click();
      await expect(page.getByTestId("esign-settings-notice")).toHaveText(
        "A new webhook URL was issued. Copy it now — the token is shown once and only its hash is stored.",
        { timeout: 20_000 },
      );
      const webhookUrl = page.getByTestId(`esign-webhook-url-${createdId}`);
      await expect(webhookUrl).toBeVisible();
      await expect(webhookUrl).toHaveValue(/\/api\/v1\/webhooks\/esign\/[A-Za-z0-9_-]+$/);
      await expect(row).toContainText("Webhook token: configured");

      // The send dialog must surface the untested connection honestly.
      await page.goto(`/clients/${client.id}`);
      await expect(page.getByTestId("esign-status-panel")).toBeVisible({
        timeout: 30_000,
      });
      await page.getByTestId("esign-open-send").click();
      await expect(page.getByTestId("esign-send-dialog")).toBeVisible();
      await expect(page.getByTestId("esign-send-dialog")).toContainText(label);
      await expect(page.getByTestId("esign-send-dialog")).toContainText("(not ready)");
      await expect(page.getByTestId("esign-send-dialog")).toContainText(
        "This connection is disabled or not connected.",
      );
      await expect(page.getByTestId("esign-send-submit")).toBeDisabled();
      // Close via Cancel; the dialog's close button is labelled.
      await page.getByTestId("esign-send-dialog").getByRole("button", { name: "Cancel" }).click();
      await expect(page.getByTestId("esign-send-dialog")).toHaveCount(0);

      // --- delete the scratch connection through the UI -----------------------
      await page.goto("/settings/esign");
      await expect(page.getByTestId(`esign-connection-${createdId}`)).toBeVisible({
        timeout: 30_000,
      });
      page.once("dialog", (dialog) => void dialog.accept());
      await page.getByTestId(`esign-delete-${createdId}`).click();
      await expect(page.getByTestId("esign-settings-notice")).toHaveText(
        "Connection deleted.",
        { timeout: 20_000 },
      );
      await expect(page.getByTestId(`esign-connection-${createdId}`)).toHaveCount(0);
      createdId = null;
    } finally {
      try {
        const current = await get<ExportSettingView>("/esign/export-settings");
        if (current.enabled !== originalExport.enabled) {
          await put<ExportSettingView>("/esign/export-settings", {
            enabled: originalExport.enabled,
          });
        }
      } catch {
        // Best-effort restore; the isolated org is not reused.
      }
      if (createdId !== null) {
        try {
          await del(`/esign/connections/${createdId}`);
        } catch {
          // Best-effort cleanup; the scratch label keeps reruns unique.
        }
      }
    }
  } finally {
    await context.close();
  }
});
