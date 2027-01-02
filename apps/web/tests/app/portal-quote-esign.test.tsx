// Integration test: portal quote detail shows the client's e-signature status
// and only offers the signed-copy download when the server says it is ready.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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

function quote(esign: Record<string, unknown> | null): Record<string, unknown> {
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

function setupApi(detail: Record<string, unknown>): MockApi {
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
  return mock;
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

  it("no e-signature summary: shows the quote without a signing card", async () => {
    setupApi(quote(null));
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    expect(await screen.findByTestId("portal-quote-lines")).toBeInTheDocument();
    expect(screen.queryByTestId("portal-quote-esign")).toBeNull();
  });

  it("failed quote read: shows the page error state and no download action", async () => {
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
    mock.on("GET", "/api/v1/portal/quotes/q1", () => ({
      status: 404,
      json: { error: { message: "Quote not found" } },
    }));
    mock.install();
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /couldn't open this quote/i,
    );
    expect(screen.queryByTestId("portal-quote-signed-copy")).toBeNull();
  });

  it("sent for signature: refers to the nominated signers without internal details", async () => {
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
    expect(card).toHaveTextContent(/The signers will receive the signing link by email/);
    expect(card.textContent ?? "").not.toMatch(/dropbox|envelope|provider/i);
  });

  it("viewed: neutral wording does not attribute the open to the portal user", async () => {
    setupApi(
      quote({
        status: "viewed",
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
    expect(card).toHaveTextContent("The signing document has been opened.");
    expect(card.textContent ?? "").not.toContain("You have opened");
  });

  it("downloads the signed copy for this quote and recovers after success", async () => {
    const mock = setupApi(
      quote({
        status: "signed",
        signed_copy_available: true,
        certificate_available: false,
        signed_at: "2026-12-03T12:00:00Z",
      }),
    );
    const createObjectURL = vi.fn(() => "blob:signed-copy");
    const revokeObjectURL = vi.fn();
    Object.defineProperty(URL, "createObjectURL", {
      value: createObjectURL,
      configurable: true,
    });
    Object.defineProperty(URL, "revokeObjectURL", {
      value: revokeObjectURL,
      configurable: true,
    });
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => undefined);
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const path = "/api/v1/portal/quotes/q1/esign/signed-copy";
    mock.on("GET", path, async () => {
      await gate;
      return {
        headers: {
          "content-disposition": 'attachment; filename="quote-Q-1001-signed.pdf"',
        },
        json: {},
      };
    });
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    const button = await screen.findByTestId("portal-quote-signed-copy");
    fireEvent.click(button);
    await waitFor(() => expect(screen.getByTestId("portal-quote-signed-copy")).toBeDisabled());
    expect(screen.getByTestId("portal-quote-signed-copy")).toHaveTextContent("Downloading…");
    expect(mock.callsTo("GET", path)).toHaveLength(1);
    release();
    await waitFor(() =>
      expect(screen.getByTestId("portal-quote-signed-copy")).toBeEnabled(),
    );
    expect(createObjectURL).toHaveBeenCalledTimes(1);
    expect(click).toHaveBeenCalledTimes(1);
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:signed-copy");
    click.mockRestore();
  });

  it("shows the server's rejected-download failure and recovers the button", async () => {
    const mock = setupApi(
      quote({
        status: "signed",
        signed_copy_available: true,
        certificate_available: false,
        signed_at: "2026-12-03T12:00:00Z",
      }),
    );
    const path = "/api/v1/portal/quotes/q1/esign/signed-copy";
    mock.on("GET", path, () => ({
      status: 409,
      json: { error: { message: "The signed copy is held for review." } },
    }));
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    const button = await screen.findByTestId("portal-quote-signed-copy");
    fireEvent.click(button);
    expect(await screen.findByTestId("portal-quote-signed-copy-error")).toHaveTextContent(
      /held for review/i,
    );
    expect(screen.getByTestId("portal-quote-signed-copy")).toBeEnabled();
    expect(mock.callsTo("GET", path)).toHaveLength(1);
  });

  it("expired session on signed-copy download shows an actionable sign-in message", async () => {
    const mock = setupApi(
      quote({
        status: "signed",
        signed_copy_available: true,
        certificate_available: false,
        signed_at: "2026-12-03T12:00:00Z",
      }),
    );
    const path = "/api/v1/portal/quotes/q1/esign/signed-copy";
    mock.on("GET", path, () => ({
      status: 401,
      json: { error: { message: "unauthorized" } },
    }));
    // Fail refresh too so the binary fetch surfaces the 401 instead of
    // rotating and retrying.
    mock.on("POST", "/api/v1/portal/refresh", () => ({
      status: 401,
      json: { error: { message: "session expired" } },
    }));
    render(
      <PortalAuthProvider>
        <PortalQuotePage />
      </PortalAuthProvider>,
    );
    fireEvent.click(await screen.findByTestId("portal-quote-signed-copy"));
    expect(await screen.findByTestId("portal-quote-signed-copy-error")).toHaveTextContent(
      /session has expired.*Sign in again/i,
    );
    expect(screen.queryByText(/^unauthorized$/)).toBeNull();
  });
});
