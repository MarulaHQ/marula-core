// Integration test: portal quote detail shows the client's e-signature status
// and only offers the signed-copy download when the server says it is ready.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import PortalQuotePage from "../../app/portal/quotes/[id]/page";
import { PortalAuthProvider } from "../../lib/portal-api";
import { MockApi } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/portal/quotes/q1",
  useParams: () => ({ id: "q1" }),
}));

function seedPortalTokens(): void {
  window.localStorage.setItem(
    "marula-portal-tokens",
    JSON.stringify({
      access_token: "a",
      refresh_token: "r",
      session_id: "s",
      expires_in: 3600,
    }),
  );
}

function quote(esign: Record<string, unknown>): Record<string, unknown> {
  return {
    id: "q1",
    number: "Q-1001",
    status: "accepted",
    currency: "USD",
    issued_on: "2026-12-01",
    valid_until: "2027-01-01",
    notes: "Network refresh",
    terms: null,
    subtotal_minor: 100000,
    tax_rate_bps: 0,
    tax_minor: 0,
    total_minor: 100000,
    sent_at: "2026-12-01T10:00:00Z",
    decided_at: "2026-12-02T10:00:00Z",
    created_at: "2026-12-01T09:00:00Z",
    lines: [],
    esign,
  };
}

function setupApi(detail: Record<string, unknown>): void {
  const mock = new MockApi();
  mock.on("POST", "/api/v1/portal/refresh", () => ({
    json: { access_token: "a", expires_in: 3600 },
  }));
  mock.on("GET", "/api/v1/portal/me", () => ({
    json: {
      id: "u1",
      org_id: "o1",
      client_id: "c1",
      email: "ops@acme.com",
      display_name: "Ops User",
      role: "contact",
    },
  }));
  mock.on("GET", "/api/v1/portal/quotes/q1", () => ({ json: detail }));
  mock.install();
}

beforeEach(() => {
  cleanup();
  window.localStorage.clear();
  seedPortalTokens();
});

describe("/portal/quotes/[id] e-signature summary", () => {
  it("signed with available copy: shows status and the download button", async () => {
    setupApi(
      quote({
        status: "signed",
        signed_copy_available: true,
        certificate_available: true,
        signed_at: "2026-12-03T12:00:00Z",
      }),
    );
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    const card = await screen.findByTestId("portal-quote-esign");
    expect(card).toHaveTextContent(/Signed on/);
    expect(screen.getByTestId("portal-quote-signed-copy")).toBeInTheDocument();
    expect(card.textContent ?? "").not.toMatch(/dropbox|envelope|provider/i);
  });

  it("signed but copy still being prepared: no dead download button", async () => {
    setupApi(
      quote({
        status: "signed",
        signed_copy_available: false,
        certificate_available: false,
        signed_at: "2026-12-03T12:00:00Z",
      }),
    );
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    const card = await screen.findByTestId("portal-quote-esign");
    expect(card).toHaveTextContent(/being prepared/i);
    expect(screen.queryByTestId("portal-quote-signed-copy")).toBeNull();
  });

  it("sent for signature: tells the client to check email without internal details", async () => {
    setupApi(
      quote({
        status: "sent",
        signed_copy_available: false,
        certificate_available: false,
        signed_at: null,
      }),
    );
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    const card = await screen.findByTestId("portal-quote-esign");
    expect(card).toHaveTextContent(/Check your email for the signing link/);
    expect(card.textContent ?? "").not.toMatch(/dropbox|envelope|provider/i);
  });
});
