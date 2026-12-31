// Credit-note issue form: free-standing foreign credits carry an explicit FX
// rate, and refusals/empty input keep the draft open for retry.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { AuthProvider } from "../../lib/api";
import CreditNotesPage from "../../app/billing/credit-notes/page";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/billing/credit-notes",
  useSearchParams: () => new URLSearchParams("client=70000000-0000-4000-8000-000000000001"),
}));

const CLIENT = "70000000-0000-4000-8000-000000000001";

function creditResponse() {
  return {
    id: "cn-1",
    org_id: "org",
    number: "CRN-000001",
    client_id: CLIENT,
    issued_against_invoice_id: null,
    status: "issued",
    currency: "EUR",
    total_minor: 10000,
    applied_minor: 0,
    refunded_minor: 0,
    reason: null,
    fx_rate_used: "1.100000000000",
    fx_rate_date: "2026-12-31",
    fx_source: "manual",
    base_total_minor: 11000,
    created_by: null,
    created_at: "2026-12-31T00:00:00Z",
    updated_at: "2026-12-31T00:00:00Z",
    mutation: {
      after: null,
      before: null,
      seq: 1,
      updated_at: "2026-12-31T00:00:00Z",
      version: 1,
      idempotency_key: "k",
    },
  };
}

function setupMock(
  post: (calls: number) => { status?: number; json: unknown } = () => ({
    json: creditResponse(),
  }),
): MockApi {
  const mock = new MockApi();
  let creditPosts = 0;
  mock.on("GET", "/api/v1/me", () => ({
    json: { ...ME_FIXTURE, permissions: ["financial:read"] },
  }));
  mock.on("GET", "/api/v1/credit-notes", () => ({ json: [] }));
  mock.on("GET", "/api/v1/clients", () => ({
    json: [
      {
        id: CLIENT,
        name: "Acme",
        display_name: null,
        notes: null,
        created_at: "2026-01-01T00:00:00Z",
      },
    ],
  }));
  mock.on("GET", "/api/v1/invoices", () => ({ json: [] }));
  mock.on("GET", "/api/v1/stock-locations", () => ({ json: [] }));
  mock.on("GET", "/api/v1/settings/org", () => ({ json: { values: [] } }));
  mock.on("POST", "/api/v1/credit-notes", () => {
    creditPosts += 1;
    return post(creditPosts);
  });
  mock.install();
  return mock;
}

function renderPage() {
  render(
    <AuthProvider>
      <CreditNotesPage />
    </AuthProvider>,
  );
}

async function openIssueDialog() {
  const user = userEvent.setup();
  await user.click(await screen.findByTestId("issue-credit-note"));
  const total = await screen.findByLabelText("Credit value");
  const currency = screen.getByLabelText("Currency");
  await user.type(total, "100");
  await user.clear(currency);
  await user.type(currency, "EUR");
  await user.type(screen.getByLabelText("FX rate to base currency (foreign credits)"), "1.10");
  return user;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("/billing/credit-notes", () => {
  it("sends fx_rate for a free-standing foreign-currency credit", async () => {
    const mock = setupMock();
    renderPage();
    const user = await openIssueDialog();
    await user.click(screen.getByRole("button", { name: "Issue" }));

    await waitFor(() =>
      expect(mock.callsTo("POST", "/api/v1/credit-notes")).toHaveLength(1),
    );
    const body = mock.lastBody<{
      currency: string;
      fx_rate: string | null;
      total_minor: number;
    }>("POST", "/api/v1/credit-notes");
    expect(body.currency).toBe("EUR");
    expect(body.fx_rate).toBe("1.10");
    expect(body.total_minor).toBe(10000);
    cleanup();
  });

  it("keeps the draft and allows a retry after a 422 refusal", async () => {
    const mock = setupMock((calls) =>
      calls === 1
        ? {
            status: 422,
            json: { error: { reason: "validation_failed", message: "Credit note rejected" } },
          }
        : { json: creditResponse() },
    );
    renderPage();
    const user = await openIssueDialog();
    await user.click(screen.getByRole("button", { name: "Issue" }));

    await screen.findByText("Credit note rejected");
    expect(screen.getByLabelText("Credit value")).toHaveValue(100);
    expect(screen.getByLabelText("Currency")).toHaveValue("EUR");
    expect(screen.getByLabelText("FX rate to base currency (foreign credits)")).toHaveValue(
      "1.10",
    );
    expect(mock.callsTo("POST", "/api/v1/credit-notes")).toHaveLength(1);

    await user.click(screen.getByRole("button", { name: "Issue" }));
    await waitFor(() =>
      expect(mock.callsTo("POST", "/api/v1/credit-notes")).toHaveLength(2),
    );
    await waitFor(() => expect(screen.queryByText("Credit note rejected")).toBeNull());
    cleanup();
  });

  it("sends no request for an empty credit value", async () => {
    const mock = setupMock();
    renderPage();
    const user = userEvent.setup();
    await user.click(await screen.findByTestId("issue-credit-note"));
    await screen.findByLabelText("Credit value");
    await user.click(screen.getByRole("button", { name: "Issue" }));
    await screen.findByText("Credit value must be greater than zero.");
    expect(mock.callsTo("POST", "/api/v1/credit-notes")).toHaveLength(0);
    cleanup();
  });
});
