// Flow 27 — Tax foundation admin journey (issue #426).
//
// One Playwright flow in both themes: legal profile, registration, tax code,
// starter release copy -> publish -> activate, then a deterministic ZA preview
// calculation. Stateful rows carry a unique suffix, the previous release and
// legal profile are restored afterwards, and all writes use unique idempotency
// keys so the flow is order-independent on a dirty demo org.
import { expect, test } from "../helpers/harness";
import { authedFetch } from "../helpers/api";

interface TaxProfile {
  legal_name: string | null;
  legal_address_line1: string | null;
  legal_address_line2: string | null;
  legal_city: string | null;
  legal_region: string | null;
  legal_postal_code: string | null;
  legal_country: string | null;
  tax_contact_email: string | null;
}

interface TaxReleaseRow {
  id: string;
  label: string;
  status: string;
}

interface TaxReleasesResponse {
  items: TaxReleaseRow[];
  selected_release_id: string | null;
}

interface TaxCodeRow {
  id: string;
  code: string;
}

test("tax settings: profile, registration, code, release lifecycle and preview @surface:settings", async ({
  authedPage,
  ownerTokens,
}) => {
  const call = authedFetch(ownerTokens.access_token);
  const get = <T,>(path: string) => call<T>(path);
  const post = <T,>(path: string, body?: unknown) => call<T>(path, { method: "POST", body });
  const patch = <T,>(path: string, body?: unknown) => call<T>(path, { method: "PATCH", body });

  const suffix = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  const uniqueKey = (label: string) => `e2e-tax-${label}-${suffix}`;
  const releaseLabel = `E2E starter copy ${suffix}`;
  const codeValue = `e2e_${suffix}`.replace(/[^a-z0-9_]/g, "_");
  const registrationNumber = `E2E-${suffix}`;

  const originalProfile = await get<TaxProfile>("/tax/org-profile");
  const originalReleases = await get<TaxReleasesResponse>("/tax/releases");
  const originalSelected = originalReleases.selected_release_id;
  let createdReleaseId: string | null = null;
  let createdCodeId: string | null = null;
  let createdRegistrationId: string | null = null;

  try {
    await authedPage.goto("/settings/tax");
    await expect(authedPage.getByTestId("tax-settings-page")).toBeVisible({ timeout: 30_000 });
    await expect(authedPage.getByTestId("tax-boundary-note")).toContainText(
      "Quotes, invoices and credit notes do not yet stamp tax snapshots",
    );
    await expect(authedPage.getByTestId("tax-readonly-note")).toHaveCount(0);

    // --- legal profile -------------------------------------------------------
    await authedPage.getByTestId("tax-legal-name").fill(`E2E Tax Co ${suffix}`);
    await authedPage.getByTestId("tax-legal-country").fill("ZA");
    await authedPage.getByTestId("tax-profile-save").click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText("Legal profile saved.", {
      timeout: 20_000,
    });

    // --- registration --------------------------------------------------------
    await authedPage.getByTestId("tax-tab-registrations").click();
    await expect(authedPage.getByTestId("tax-registrations-panel")).toBeVisible();
    await authedPage.getByTestId("tax-reg-country").fill("ZA");
    await authedPage.getByTestId("tax-reg-number").fill(registrationNumber);
    await authedPage.getByTestId("tax-reg-add").click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText("Registration recorded.", {
      timeout: 20_000,
    });
    await expect(authedPage.getByTestId("tax-registrations-panel")).toContainText(registrationNumber);
    const registrationsNow = await get<{
      items: { id: string; registration_number: string }[];
    }>("/tax/registrations");
    createdRegistrationId =
      registrationsNow.items.find((row) => row.registration_number === registrationNumber)?.id ??
      null;

    // --- tax code ------------------------------------------------------------
    await authedPage.getByTestId("tax-tab-codes").click();
    await expect(authedPage.getByTestId("tax-codes-panel")).toBeVisible();
    await authedPage.getByTestId("tax-code-value").fill(codeValue);
    await authedPage.getByTestId("tax-code-label").fill(`E2E code ${suffix}`);
    await authedPage.getByTestId("tax-code-add").click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText("Tax code saved.", {
      timeout: 20_000,
    });
    await expect(authedPage.getByTestId("tax-codes-panel")).toContainText(codeValue);
    const codesNow = await get<{ items: TaxCodeRow[] }>("/tax/codes");
    createdCodeId = codesNow.items.find((code) => code.code === codeValue)?.id ?? null;

    // --- starter release copy -> publish -> activate -------------------------
    await authedPage.getByTestId("tax-tab-releases").click();
    await expect(authedPage.getByTestId("tax-releases-panel")).toBeVisible();
    await authedPage.getByTestId("tax-release-label").fill(releaseLabel);
    await authedPage.getByTestId("tax-copy-starter-starter-2026-01").click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText(
      "Starter release copied to draft.",
      { timeout: 20_000 },
    );
    const copiedReleases = await get<TaxReleasesResponse>("/tax/releases");
    createdReleaseId =
      copiedReleases.items.find((release) => release.label === releaseLabel)?.id ?? null;
    expect(createdReleaseId, "the copied release is listed").toBeTruthy();

    const releaseRow = () =>
      authedPage.locator('[data-testid^="tax-release-"]').filter({ hasText: releaseLabel });
    await expect(releaseRow()).toContainText("draft", { timeout: 20_000 });
    await releaseRow().getByRole("button", { name: "Publish", exact: true }).click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText("Release published.", {
      timeout: 30_000,
    });
    await expect(releaseRow()).toContainText("published", { timeout: 20_000 });
    await releaseRow().getByRole("button", { name: "Activate", exact: true }).click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText("Release activated.", {
      timeout: 20_000,
    });
    await expect(releaseRow()).toContainText("selected", { timeout: 20_000 });

    expect(createdCodeId, "the copied code is listed").toBeTruthy();
    const previewClient = await post<{ id: string }>("/clients", {
      name: `E2E Tax Client ${suffix}`,
    });
    await call<unknown>(`/tax/clients/${previewClient.id}/profile`, {
      method: "PUT",
      body: {
        legal_name: `E2E Tax Client ${suffix}`,
        country: "ZA",
        idempotency_key: uniqueKey("preview-client-profile"),
      },
    });

    // --- preview calculation (ZA standard 15% on ZAR 100.00) ------------------
    await authedPage.getByTestId("tax-tab-preview").click();
    await expect(authedPage.getByTestId("tax-preview-panel")).toBeVisible();
    await authedPage.getByTestId("tax-calc-client").fill(previewClient.id);
    await authedPage.getByTestId("tax-calc-code").selectOption(createdCodeId!);
    await authedPage.getByTestId("tax-calc-currency").fill("ZAR");
    await authedPage.getByTestId("tax-calc-tax-point").fill("2026-12-31");
    await authedPage.getByTestId("tax-calc-amount").fill("10000");
    await authedPage.getByTestId("tax-calc-run").click();
    await expect(authedPage.getByTestId("tax-action-notice")).toHaveText("Calculation complete.", {
      timeout: 20_000,
    });
    await expect(authedPage.getByTestId("tax-calc-result")).toContainText("final");
    await expect(authedPage.getByTestId("tax-calc-result")).toContainText("Net: 10000");
    await expect(authedPage.getByTestId("tax-calc-result")).toContainText("Tax: 1500");
    await expect(authedPage.getByTestId("tax-calc-result")).toContainText("Gross: 11500");
  } finally {
    // Recover identifiers created before an assertion failed.
    try {
      if (!createdReleaseId) {
        const rows = await get<TaxReleasesResponse>("/tax/releases");
        createdReleaseId = rows.items.find((release) => release.label === releaseLabel)?.id ?? null;
      }
    } catch {
      // Best-effort recovery.
    }
    try {
      if (!createdCodeId) {
        const rows = await get<{ items: TaxCodeRow[] }>("/tax/codes");
        createdCodeId = rows.items.find((code) => code.code === codeValue)?.id ?? null;
      }
    } catch {
      // Best-effort recovery.
    }
    try {
      if (!createdRegistrationId) {
        const rows = await get<{
          items: { id: string; registration_number: string }[];
        }>("/tax/registrations");
        createdRegistrationId =
          rows.items.find((row) => row.registration_number === registrationNumber)?.id ?? null;
      }
    } catch {
      // Best-effort recovery.
    }
    // Restore the previous selected release (including an initially unset
    // selection) and retire the scratch release.
    if (createdReleaseId) {
      try {
        if (originalSelected && originalSelected !== createdReleaseId) {
          await post(`/tax/releases/${originalSelected}/activate`, {
            idempotency_key: uniqueKey("restore-release"),
          });
        } else if (!originalSelected) {
          await post(`/tax/releases/${createdReleaseId}/deactivate`, {
            idempotency_key: uniqueKey("clear-selection"),
          });
        }
        await post(`/tax/releases/${createdReleaseId}/retire`, {
          idempotency_key: uniqueKey("retire-release"),
        });
      } catch {
        // Best-effort cleanup; the scratch label keeps reruns unique.
      }
    }
    if (createdRegistrationId) {
      try {
        await post("/tax/registrations", {
          id: createdRegistrationId,
          kind: "vat",
          country: "ZA",
          registration_number: registrationNumber,
          status: "inactive",
          idempotency_key: uniqueKey("deactivate-registration"),
        });
      } catch {
        // Best-effort cleanup.
      }
    }
    if (createdCodeId) {
      try {
        await post(`/tax/codes/${createdCodeId}/retire`, {
          idempotency_key: uniqueKey("retire-code"),
        });
      } catch {
        // Best-effort cleanup.
      }
    }
    try {
      await patch("/tax/org-profile", { ...originalProfile, idempotency_key: uniqueKey("restore-profile") });
    } catch {
      // Best-effort cleanup.
    }
  }
});
