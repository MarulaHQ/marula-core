// /settings/tax — permission gate, legal profile save, starter copy and
// preview calculation coverage.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import TaxSettingsPage from "../../app/settings/tax/page";
import { AuthProvider } from "../../lib/api";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/settings/tax",
}));

const OWNER_ME = {
  ...ME_FIXTURE,
  permissions: ["tax:read", "tax:manage"],
};
const MEMBER_ME = {
  ...ME_FIXTURE,
  permissions: ["tickets:view"],
};
const CODE_ID = "94000000-0000-4000-8000-000000000001";
const RELEASE_ID = "95000000-0000-4000-8000-000000000001";

let mock: MockApi;

function baseRoutes(me: typeof OWNER_ME, selected: string | null = null) {
  mock = new MockApi();
  mock
    .on("GET", "/api/v1/me", () => ({ json: me }))
    .on("GET", "/api/v1/tax/org-profile", () => ({
      json: { id: "org-1", name: "Acme", legal_name: "Acme Ltd", legal_country: "ZA", tax_contact_email: "" },
    }))
    .on("GET", "/api/v1/tax/registrations", () => ({ json: { items: [] } }))
    .on("GET", "/api/v1/tax/nexus", () => ({ json: { items: [] } }))
    .on("GET", "/api/v1/tax/codes", () => ({
      json: {
        items: [
          {
            id: CODE_ID,
            code: "standard",
            label: "Standard-rated",
            category: "services",
            default_treatment: "standard",
            default_pricing_behavior: "exclusive",
            active: true,
          },
        ],
      },
    }))
    .on("GET", "/api/v1/tax/starter-codes", () => ({
      json: { items: [{ code: "standard", label: "Standard-rated" }] },
    }))
    .on("GET", "/api/v1/tax/starter-releases", () => ({
      json: { items: [{ key: "starter-2026-01", label: "Starter tax rules 2026-01", rule_count: 200 }] },
    }))
    .on("GET", "/api/v1/tax/releases", () => ({
      json: {
        items: [
          {
            id: RELEASE_ID,
            label: "Starter tax rules 2026-01 (copy)",
            status: selected ? "published" : "draft",
            content_hash: selected ? "a".repeat(64) : null,
          },
        ],
        selected_release_id: selected,
      },
    }))
    .install();
}

beforeEach(() => {
  cleanup();
  window.localStorage.clear();
  seedAuthTokens();
});

function renderPage() {
  render(
    <AuthProvider>
      <TaxSettingsPage />
    </AuthProvider>,
  );
}

describe("/settings/tax", () => {
  it("non-permitted member sees the honest not-available state and makes no tax fetches", async () => {
    baseRoutes(MEMBER_ME as typeof OWNER_ME);
    renderPage();
    expect(await screen.findByTestId("settings-not-available")).toHaveTextContent(/tax:read/i);
    expect(mock.callsTo("GET", "/api/v1/tax/org-profile")).toHaveLength(0);
  });

  it("owner saves the legal profile and copies a starter release", async () => {
    baseRoutes(OWNER_ME);
    mock
      .on("PATCH", "/api/v1/tax/org-profile", () => ({
        json: { profile: { legal_name: "Acme Ltd", legal_country: "ZA" }, mutation: { seq: 1, version: 1 } },
      }))
      .on("POST", "/api/v1/tax/releases/from-starter", () => ({
        json: { release: { id: RELEASE_ID, label: "My tax rules" }, mutation: { seq: 1, version: 1 } },
      }))
      .install();
    renderPage();
    expect(await screen.findByTestId("tax-settings-page")).toBeDefined();
    fireEvent.change(screen.getByTestId("tax-legal-name"), { target: { value: "Acme Ltd" } });
    fireEvent.click(screen.getByTestId("tax-profile-save"));
    expect(await screen.findByTestId("tax-action-notice")).toHaveTextContent("Legal profile saved.");

    fireEvent.click(screen.getByTestId("tax-tab-releases"));
    fireEvent.click(await screen.findByTestId("tax-copy-starter-starter-2026-01"));
    expect(await screen.findByTestId("tax-action-notice")).toHaveTextContent("Starter release copied");
  });

  it("preview displays totals and missing facts from the calculate endpoint", async () => {
    baseRoutes(OWNER_ME, RELEASE_ID);
    mock
      .on("POST", "/api/v1/tax/calculate", () => ({
        json: {
          status: "needs_review",
          currency: { minor: 0, currency: "USD" },
          subtotal_net: { minor: 10000, currency: "USD" },
          tax_total: { minor: 0, currency: "USD" },
          gross_total: { minor: 10000, currency: "USD" },
          missing_facts: [{ code: "no_tax_rule", line_id: "preview-1", detail: "no rule" }],
        },
      }))
      .install();
    renderPage();
    fireEvent.click(await screen.findByTestId("tax-tab-preview"));
    fireEvent.click(screen.getByTestId("tax-calc-run"));
    const result = await screen.findByTestId("tax-calc-result");
    expect(result).toHaveTextContent("needs_review");
    expect(result).toHaveTextContent("no_tax_rule");
  });

  it("shows a failed codes read as an error and recovers on retry", async () => {
    baseRoutes(OWNER_ME);
    let failCodes = true;
    mock.on("GET", "/api/v1/tax/codes", () =>
      failCodes
        ? { status: 503, json: { error: { message: "tax codes unavailable" } } }
        : { json: { items: [] } },
    );
    renderPage();
    fireEvent.click(await screen.findByTestId("tax-tab-codes"));
    expect(await screen.findByTestId("tax-read-error-codes")).toHaveTextContent(
      "tax codes unavailable",
    );
    expect(screen.queryByText("No tax codes.")).toBeNull();
    failCodes = false;
    fireEvent.click(screen.getByTestId("tax-retry"));
    expect(await screen.findByText("No tax codes.")).toBeDefined();
    expect(screen.queryByTestId("tax-read-error-codes")).toBeNull();
  });

  it("shows empty codes and releases without presenting a failure as empty", async () => {
    baseRoutes(OWNER_ME);
    mock
      .on("GET", "/api/v1/tax/codes", () => ({ json: { items: [] } }))
      .on("GET", "/api/v1/tax/releases", () => ({
        json: { items: [], selected_release_id: null },
      }));
    renderPage();
    fireEvent.click(await screen.findByTestId("tax-tab-codes"));
    expect(await screen.findByText("No tax codes.")).toBeDefined();
    fireEvent.click(screen.getByTestId("tax-tab-releases"));
    expect(
      await screen.findByText("No tax releases yet. Copy a starter release to begin."),
    ).toBeDefined();
    expect(screen.queryByTestId("tax-read-error-releases")).toBeNull();
  });

  it("keeps a rejected save visible and reports invalid preview amounts without calling the API", async () => {
    baseRoutes(OWNER_ME, RELEASE_ID);
    mock.on("PATCH", "/api/v1/tax/org-profile", () => ({
      status: 422,
      json: { error: { message: "legal country must be a two-letter ISO code" } },
    }));
    renderPage();
    expect(await screen.findByTestId("tax-settings-page")).toBeDefined();
    fireEvent.click(screen.getByTestId("tax-profile-save"));
    expect(await screen.findByTestId("tax-action-error")).toHaveTextContent(
      "legal country must be a two-letter ISO code",
    );
    expect(screen.queryByTestId("tax-action-notice")).toBeNull();

    fireEvent.click(screen.getByTestId("tax-tab-preview"));
    fireEvent.change(screen.getByTestId("tax-calc-amount"), { target: { value: "10,000" } });
    fireEvent.click(screen.getByTestId("tax-calc-run"));
    expect(await screen.findByTestId("tax-action-error")).toHaveTextContent(/whole number/i);
    expect(mock.callsTo("POST", "/api/v1/tax/calculate")).toHaveLength(0);
  });

  it("clears a section read error after a successful mutation refresh", async () => {
    baseRoutes(OWNER_ME);
    let failCodes = true;
    mock
      .on("GET", "/api/v1/tax/codes", () =>
        failCodes
          ? { status: 503, json: { error: { message: "codes unavailable" } } }
          : {
              json: {
                items: [
                  {
                    id: CODE_ID,
                    code: "standard",
                    label: "Standard-rated",
                    category: "services",
                    default_treatment: "standard",
                    default_pricing_behavior: "exclusive",
                    active: true,
                  },
                ],
              },
            },
      )
      .on("POST", "/api/v1/tax/codes", () => ({
        json: { tax_code: { id: CODE_ID, code: "new_code", active: true } },
      }));
    renderPage();
    fireEvent.click(await screen.findByTestId("tax-tab-codes"));
    expect(await screen.findByTestId("tax-read-error-codes")).toBeDefined();
    failCodes = false;
    fireEvent.change(screen.getByTestId("tax-code-value"), { target: { value: "new_code" } });
    fireEvent.change(screen.getByTestId("tax-code-label"), { target: { value: "New code" } });
    fireEvent.click(screen.getByTestId("tax-code-add"));
    expect(await screen.findByTestId("tax-action-notice")).toHaveTextContent("Tax code saved.");
    await waitFor(() => expect(screen.queryByTestId("tax-read-error-codes")).toBeNull());
    expect(screen.getByText("Standard-rated")).toBeDefined();
    fireEvent.click(screen.getByTestId("tax-tab-preview"));
    await waitFor(() =>
      expect((screen.getByTestId("tax-calc-run") as HTMLButtonElement).disabled).toBe(false),
    );
  });

  it("allows creating a tax profile for a client with no profile yet", async () => {
    baseRoutes(OWNER_ME);
    const clientId = "94000000-0000-4000-8000-000000000099";
    mock
      .on("GET", `/api/v1/tax/clients/${clientId}/profile`, () => ({
        status: 404,
        json: { error: { message: "not found" } },
      }))
      .on("PUT", `/api/v1/tax/clients/${clientId}/profile`, () => ({
        json: { profile: { client_id: clientId, legal_name: "Fresh Client", country: "ZA" } },
      }));
    renderPage();
    fireEvent.click(await screen.findByTestId("tax-tab-parties"));
    fireEvent.change(screen.getByTestId("tax-client-id"), { target: { value: clientId } });
    fireEvent.click(screen.getByTestId("tax-client-load"));
    await waitFor(() =>
      expect((screen.getByTestId("tax-client-save") as HTMLButtonElement).disabled).toBe(false),
    );
    fireEvent.click(screen.getByTestId("tax-client-save"));
    expect(await screen.findByTestId("tax-action-notice")).toHaveTextContent(
      "Client tax profile saved.",
    );
    expect(mock.callsTo("PUT", `/api/v1/tax/clients/${clientId}/profile`)).toHaveLength(1);
  });
});
